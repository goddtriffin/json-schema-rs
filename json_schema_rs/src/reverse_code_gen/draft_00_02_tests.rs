//! The drafts 00 to 02 targets of [`super::rewrite`]: each golden is checked against the
//! official metaschema of its draft, and where the rewrite changes keywords, the written
//! document read back accepts and rejects what the draft-04 document does.

use super::draft_00_02_reader::{metaschema, to_draft_03};
use super::draft_03_reader::to_draft_04;
use super::*;
use crate::json_schema::Schema;
use std::sync::OnceLock;

/// The rewritten document, the errors, and whether the document conforms to its draft's
/// metaschema.
type Outcome = (Value, Vec<ReverseCodeGenError>, bool);

const DRAFTS: [TargetDialect; 3] = [
    TargetDialect::Draft00,
    TargetDialect::Draft01,
    TargetDialect::Draft02,
];

/// The number of `dialect`, as the readers take it.
fn number(dialect: TargetDialect) -> u8 {
    match dialect {
        TargetDialect::Draft00 => 0,
        TargetDialect::Draft01 => 1,
        _ => 2,
    }
}

/// `body` (a draft-04 document with no definitions) rewritten in `dialect`.
fn rewritten(dialect: TargetDialect, mut body: Value) -> Outcome {
    let mut errors: Vec<ReverseCodeGenError> = Vec::new();
    rewrite(
        dialect,
        &mut body,
        &mut Map::new(),
        "/definitions",
        &mut errors,
    );
    let conforms: bool = conforms(dialect, &body);
    (body, errors, conforms)
}

/// `body` rewritten in each of drafts 00 to 02.
fn rewritten_in_each(body: &Value) -> Vec<Outcome> {
    DRAFTS
        .iter()
        .map(|dialect: &TargetDialect| rewritten(*dialect, body.clone()))
        .collect()
}

/// Whether `document` conforms to the metaschema of `dialect`.
fn conforms(dialect: TargetDialect, document: &Value) -> bool {
    static METASCHEMAS: [OnceLock<Schema>; 3] = [OnceLock::new(), OnceLock::new(), OnceLock::new()];
    let draft: u8 = number(dialect);
    let metaschema: &Schema = METASCHEMAS[usize::from(draft)].get_or_init(|| {
        Schema::try_from(to_draft_04(metaschema(draft)).to_string()).expect("metaschema")
    });
    crate::validate(metaschema, document).is_ok()
}

fn unrepresentable(dialect: TargetDialect, keyword: &str, pointer: &str) -> ReverseCodeGenError {
    ReverseCodeGenError::UnrepresentableKeyword {
        dialect,
        keyword: keyword.to_string(),
        pointer: pointer.to_string(),
    }
}

/// Whether the draft-04 `document` accepts `instance`.
fn draft_04_accepts(mut document: Value, instance: &Value) -> bool {
    document["$schema"] = json!("http://json-schema.org/draft-04/schema#");
    let schema: Schema = Schema::try_from(document.to_string()).expect("schema");
    crate::validate(&schema, instance).is_ok()
}

/// The verdicts of the draft-04 `body` on `instances`, once as written and once rewritten in
/// each of drafts 00 to 02 and read back.
fn verdicts(body: &Value, instances: &[Value]) -> (Vec<bool>, Vec<Vec<bool>>) {
    let model: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| draft_04_accepts(body.clone(), instance))
        .collect();
    let targets: Vec<Vec<bool>> = DRAFTS
        .iter()
        .map(|dialect: &TargetDialect| {
            let (document, _, _): Outcome = rewritten(*dialect, body.clone());
            let read: Value = to_draft_04(to_draft_03(document, number(*dialect)));
            instances
                .iter()
                .map(|instance: &Value| draft_04_accepts(read.clone(), instance))
                .collect()
        })
        .collect();
    (model, targets)
}

/// `verdicts`, with the model's verdicts as the expected ones of every draft.
fn expected_and_actual(body: &Value, instances: &[Value]) -> (Vec<Vec<bool>>, Vec<Vec<bool>>) {
    let (model, targets): (Vec<bool>, Vec<Vec<bool>>) = verdicts(body, instances);
    (vec![model; 3], targets)
}

// --- the readers ---

#[test]
fn the_reader_reads_a_property_without_optional_as_required() {
    let expected: Value = json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "properties": {"a": {}, "b": {}},
        "required": ["a"]
    });
    let actual: Value = to_draft_04(to_draft_03(
        json!({"properties": {"a": {}, "b": {"optional": true}}}),
        0,
    ));
    assert_eq!(expected, actual);
}

#[test]
fn each_metaschema_rejects_a_boolean_property_schema() {
    let expected: Vec<bool> = vec![false; 3];
    let actual: Vec<bool> = DRAFTS
        .iter()
        .map(|dialect: &TargetDialect| conforms(*dialect, &json!({"properties": {"a": true}})))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn each_metaschema_rejects_a_disallow_holding_a_schema() {
    let expected: Vec<bool> = vec![false; 3];
    let actual: Vec<bool> = DRAFTS
        .iter()
        .map(|dialect: &TargetDialect| {
            conforms(*dialect, &json!({"disallow": [{"type": "string"}]}))
        })
        .collect();
    assert_eq!(expected, actual);
}

// --- `optional` ---

#[test]
fn a_property_not_required_is_marked_optional() {
    let expected: Vec<Outcome> = vec![
        (
            json!({
                "type": "object",
                "properties": {
                    "a": {"type": "string"},
                    "b": {"type": "integer", "optional": true}
                }
            }),
            vec![],
            true,
        );
        3
    ];
    let actual: Vec<Outcome> = rewritten_in_each(&json!({
        "type": "object",
        "properties": {"a": {"type": "string"}, "b": {"type": "integer"}},
        "required": ["a"]
    }));
    assert_eq!(expected, actual);
}

#[test]
fn optional_and_required_properties_accept_what_draft_04_does() {
    let body: Value = json!({
        "type": "object",
        "properties": {"a": {"type": "string"}, "b": {"type": "integer"}},
        "required": ["a"]
    });
    let instances: Vec<Value> = vec![
        json!({"a": "x"}),
        json!({"a": "x", "b": 1}),
        json!({"b": 1}),
        json!({"a": "x", "b": "y"}),
        json!({}),
    ];
    let (expected, actual): (Vec<Vec<bool>>, Vec<Vec<bool>>) =
        expected_and_actual(&body, &instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_required_name_with_no_property_gets_an_entry() {
    let expected: Vec<Outcome> = vec![(json!({"properties": {"a": {}}}), vec![], true); 3];
    let actual: Vec<Outcome> = rewritten_in_each(&json!({"required": ["a"]}));
    assert_eq!(expected, actual);
}

#[test]
fn a_required_name_beside_closed_properties_gets_an_entry_that_disallows_all() {
    let expected: Vec<Outcome> = vec![
        (
            json!({
                "properties": {"a": {"disallow": ["any"]}},
                "additionalProperties": false
            }),
            vec![],
            true,
        );
        3
    ];
    let actual: Vec<Outcome> =
        rewritten_in_each(&json!({"required": ["a"], "additionalProperties": false}));
    assert_eq!(expected, actual);
}

#[test]
fn boolean_property_schemas_become_objects() {
    let expected: Vec<Outcome> = vec![
        (
            json!({"properties": {
                "a": {},
                "b": {"disallow": ["any"], "optional": true}
            }}),
            vec![],
            true,
        );
        3
    ];
    let actual: Vec<Outcome> = rewritten_in_each(&json!({
        "properties": {"a": true, "b": false},
        "required": ["a"]
    }));
    assert_eq!(expected, actual);
}

#[test]
fn an_optional_ref_property_moves_its_ref_into_extends() {
    let expected: Vec<Outcome> = vec![
        (
            json!({
                "definitions": {"A": {"type": "string"}},
                "properties": {"a": {"extends": [{"$ref": "#definitions.A"}], "optional": true}}
            }),
            vec![],
            true,
        ),
        (
            json!({
                "definitions": {"A": {"type": "string"}},
                "properties": {"a": {"extends": [{"$ref": "#definitions.A"}], "optional": true}}
            }),
            vec![],
            true,
        ),
        (
            json!({
                "definitions": {"A": {"type": "string"}},
                "properties": {"a": {"extends": [{"$ref": "#definitions/A"}], "optional": true}}
            }),
            vec![],
            true,
        ),
    ];
    let actual: Vec<Outcome> = rewritten_in_each(&json!({
        "definitions": {"A": {"type": "string"}},
        "properties": {"a": {"$ref": "#/definitions/A"}}
    }));
    assert_eq!(expected, actual);
}

#[test]
fn a_required_ref_property_stays_a_bare_ref() {
    let expected: Vec<Value> = vec![
        json!({"$ref": "#definitions.A"}),
        json!({"$ref": "#definitions.A"}),
        json!({"$ref": "#definitions/A"}),
    ];
    let actual: Vec<Value> = rewritten_in_each(&json!({
        "definitions": {"A": {"type": "string"}},
        "properties": {"a": {"$ref": "#/definitions/A"}},
        "required": ["a"]
    }))
    .into_iter()
    .map(|(document, _, _): Outcome| document["properties"]["a"].clone())
    .collect();
    assert_eq!(expected, actual);
}

#[test]
fn ref_properties_accept_what_draft_04_does() {
    let body: Value = json!({
        "definitions": {"A": {"type": "string"}},
        "properties": {"a": {"$ref": "#/definitions/A"}, "b": {"$ref": "#/definitions/A"}},
        "required": ["b"]
    });
    let instances: Vec<Value> = vec![
        json!({"b": "x"}),
        json!({"a": "x", "b": "y"}),
        json!({"a": 1, "b": "y"}),
        json!({"a": "x"}),
    ];
    let (expected, actual): (Vec<Vec<bool>>, Vec<Vec<bool>>) =
        expected_and_actual(&body, &instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_ref_to_a_marked_property_schema_points_past_the_mark() {
    let expected: Vec<Outcome> = [".", ".", "/"]
        .iter()
        .map(|delimiter: &&str| {
            (
                json!({"properties": {
                    "a": {"extends": [{"type": "string"}], "optional": true},
                    "b": {"$ref": format!("#properties{delimiter}a{delimiter}extends{delimiter}0")}
                }}),
                vec![],
                true,
            )
        })
        .collect();
    let actual: Vec<Outcome> = rewritten_in_each(&json!({
        "properties": {"a": {"type": "string"}, "b": {"$ref": "#/properties/a"}},
        "required": ["b"]
    }));
    assert_eq!(expected, actual);
}

#[test]
fn a_ref_to_a_marked_property_schema_accepts_what_draft_04_does() {
    let body: Value = json!({
        "properties": {"a": {"type": "string"}, "b": {"$ref": "#/properties/a"}},
        "required": ["b"]
    });
    let instances: Vec<Value> = vec![
        json!({}),
        json!({"a": "x"}),
        json!({"b": "x"}),
        json!({"b": 1}),
        json!({"a": 1, "b": "x"}),
    ];
    let (expected, actual): (Vec<Vec<bool>>, Vec<Vec<bool>>) =
        expected_and_actual(&body, &instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_ref_to_a_property_schema_with_requires_points_past_it() {
    let expected: Vec<Outcome> = [".", ".", "/"]
        .iter()
        .map(|delimiter: &&str| {
            (
                json!({"properties": {
                    "a": {"extends": [{"type": "string"}], "optional": true, "requires": "c"},
                    "b": {"$ref": format!("#properties{delimiter}a{delimiter}extends{delimiter}0")},
                    "c": {"optional": true}
                }}),
                vec![],
                true,
            )
        })
        .collect();
    let actual: Vec<Outcome> = rewritten_in_each(&json!({
        "properties": {"a": {"type": "string"}, "b": {"$ref": "#/properties/a"}, "c": {}},
        "required": ["b"],
        "dependencies": {"a": ["c"]}
    }));
    assert_eq!(expected, actual);
}

#[test]
fn a_ref_to_a_property_schema_with_requires_accepts_what_draft_04_does() {
    let body: Value = json!({
        "properties": {"a": {"type": "string"}, "b": {"$ref": "#/properties/a"}},
        "required": ["b"],
        "dependencies": {"a": ["c"]}
    });
    let instances: Vec<Value> = vec![
        json!({}),
        json!({"b": "x"}),
        json!({"a": "x", "b": "x"}),
        json!({"a": "x", "b": "x", "c": 0}),
        json!({"b": "x", "c": 0}),
    ];
    let (expected, actual): (Vec<Vec<bool>>, Vec<Vec<bool>>) =
        expected_and_actual(&body, &instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_ref_to_a_marked_boolean_property_schema_points_past_the_mark() {
    let expected: Vec<Value> = vec![
        json!({"a": {"extends": [{}], "optional": true}, "b": {"$ref": "#properties.a.extends.0"}}),
        json!({"a": {"extends": [{}], "optional": true}, "b": {"$ref": "#properties.a.extends.0"}}),
        json!({"a": {"extends": [{}], "optional": true}, "b": {"$ref": "#properties/a/extends/0"}}),
    ];
    let actual: Vec<Value> = rewritten_in_each(&json!({
        "properties": {"a": true, "b": {"$ref": "#/properties/a"}},
        "required": ["b"]
    }))
    .into_iter()
    .map(|(document, _, _): Outcome| document["properties"].clone())
    .collect();
    assert_eq!(expected, actual);
}

#[test]
fn a_uri_ref_to_a_marked_property_schema_points_past_the_mark() {
    let expected: Vec<Outcome> = vec![
        (
            json!({"properties": {
                "a": {"extends": [{"id": "http://x.test/a", "type": "string"}], "optional": true},
                "b": {"$ref": "http://x.test/a"}
            }}),
            vec![],
            true,
        );
        3
    ];
    let actual: Vec<Outcome> = rewritten_in_each(&json!({
        "properties": {
            "a": {"id": "http://x.test/a", "type": "string"},
            "b": {"$ref": "http://x.test/a"}
        },
        "required": ["b"]
    }));
    assert_eq!(expected, actual);
}

#[test]
fn a_uri_ref_to_a_marked_property_schema_accepts_what_draft_04_does() {
    let body: Value = json!({
        "properties": {
            "a": {"id": "http://x.test/a", "type": "string"},
            "b": {"$ref": "http://x.test/a"}
        },
        "required": ["b"]
    });
    let instances: Vec<Value> = vec![
        json!({}),
        json!({"a": "x"}),
        json!({"b": "x"}),
        json!({"b": 1}),
        json!({"a": 1, "b": "x"}),
    ];
    let (expected, actual): (Vec<Vec<bool>>, Vec<Vec<bool>>) =
        expected_and_actual(&body, &instances);
    assert_eq!(expected, actual);
}

// --- `requires` ---

#[test]
fn a_dependency_on_one_name_becomes_a_requires_string() {
    let expected: Vec<Outcome> = vec![
        (
            json!({"properties": {
                "a": {"optional": true, "requires": "b"},
                "b": {"optional": true}
            }}),
            vec![],
            true,
        );
        3
    ];
    let actual: Vec<Outcome> = rewritten_in_each(&json!({
        "properties": {"a": {}, "b": {}},
        "dependencies": {"a": ["b"]}
    }));
    assert_eq!(expected, actual);
}

#[test]
fn a_dependency_on_several_names_becomes_a_requires_schema() {
    let expected: Vec<Outcome> = vec![
        (
            json!({"properties": {
                "a": {"optional": true, "requires": {"properties": {"b": {}, "c": {}}}}
            }}),
            vec![],
            true,
        );
        3
    ];
    let actual: Vec<Outcome> = rewritten_in_each(&json!({
        "properties": {"a": {}},
        "dependencies": {"a": ["b", "c"]}
    }));
    assert_eq!(expected, actual);
}

#[test]
fn a_schema_dependency_becomes_a_requires_schema() {
    let expected: Vec<Outcome> = vec![
        (
            json!({"properties": {
                "a": {
                    "optional": true,
                    "requires": {"properties": {"b": {"type": "string", "optional": true}}}
                }
            }}),
            vec![],
            true,
        );
        3
    ];
    let actual: Vec<Outcome> = rewritten_in_each(&json!({
        "properties": {"a": {}},
        "dependencies": {"a": {"properties": {"b": {"type": "string"}}}}
    }));
    assert_eq!(expected, actual);
}

#[test]
fn a_dependency_of_a_name_with_no_property_gets_an_entry() {
    let expected: Vec<Outcome> = vec![
        (
            json!({"properties": {"a": {"optional": true, "requires": "b"}}}),
            vec![],
            true,
        );
        3
    ];
    let actual: Vec<Outcome> = rewritten_in_each(&json!({"dependencies": {"a": ["b"]}}));
    assert_eq!(expected, actual);
}

#[test]
fn a_dependency_on_no_names_is_dropped() {
    let expected: Vec<Outcome> = vec![(json!({}), vec![], true); 3];
    let actual: Vec<Outcome> = rewritten_in_each(&json!({"dependencies": {"a": []}}));
    assert_eq!(expected, actual);
}

#[test]
fn a_required_ref_property_with_a_dependency_moves_its_ref_into_extends() {
    let expected: Vec<Value> = vec![json!({"extends": [{"$ref": "#"}], "requires": "b"}); 3];
    let actual: Vec<Value> = rewritten_in_each(&json!({
        "properties": {"a": {"$ref": "#"}},
        "dependencies": {"a": ["b"]},
        "required": ["a"]
    }))
    .into_iter()
    .map(|(document, _, _): Outcome| document["properties"]["a"].clone())
    .collect();
    assert_eq!(expected, actual);
}

#[test]
fn a_ref_into_a_dependency_names_its_requires_position() {
    let expected: Vec<Value> = vec![
        json!({"$ref": "#properties.a.requires"}),
        json!({"$ref": "#properties.a.requires"}),
        json!({"$ref": "#properties/a/requires"}),
    ];
    let actual: Vec<Value> = rewritten_in_each(&json!({
        "properties": {"a": {}},
        "dependencies": {"a": {"type": "object"}},
        "items": {"$ref": "#/dependencies/a"}
    }))
    .into_iter()
    .map(|(document, _, _): Outcome| document["items"].clone())
    .collect();
    assert_eq!(expected, actual);
}

#[test]
fn dependencies_accept_what_draft_04_does() {
    let body: Value = json!({
        "properties": {"a": {}, "b": {}, "c": {}},
        "dependencies": {"a": ["b"], "b": ["a", "c"], "c": {"properties": {"d": {"type": "string"}}}}
    });
    let instances: Vec<Value> = vec![
        json!({}),
        json!({"a": 1}),
        json!({"a": 1, "b": 1}),
        json!({"a": 1, "b": 1, "c": 1}),
        json!({"c": 1}),
        json!({"c": 1, "d": "x"}),
        json!({"c": 1, "d": 1}),
        json!({"d": 1}),
    ];
    let (expected, actual): (Vec<Vec<bool>>, Vec<Vec<bool>>) =
        expected_and_actual(&body, &instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_dependency_on_one_name_that_is_no_string_is_unrepresentable() {
    let expected: Vec<Vec<ReverseCodeGenError>> = DRAFTS
        .iter()
        .map(|dialect: &TargetDialect| vec![unrepresentable(*dialect, "dependencies", "")])
        .collect();
    let actual: Vec<Vec<ReverseCodeGenError>> =
        rewritten_in_each(&json!({"dependencies": {"a": [1]}}))
            .into_iter()
            .map(|(_, errors, _): Outcome| errors)
            .collect();
    assert_eq!(expected, actual);
}

#[test]
fn a_dependency_on_several_names_with_one_no_string_is_unrepresentable() {
    let expected: Vec<Vec<ReverseCodeGenError>> = DRAFTS
        .iter()
        .map(|dialect: &TargetDialect| vec![unrepresentable(*dialect, "dependencies", "")])
        .collect();
    let actual: Vec<Vec<ReverseCodeGenError>> =
        rewritten_in_each(&json!({"dependencies": {"a": ["b", 1]}}))
            .into_iter()
            .map(|(_, errors, _): Outcome| errors)
            .collect();
    assert_eq!(expected, actual);
}

// --- bounds and divisors ---

#[test]
fn exclusive_bounds_become_can_equal_false() {
    let expected: Vec<Outcome> = vec![
        (
            json!({
                "minimum": 1,
                "minimumCanEqual": false,
                "maximum": 5,
                "maximumCanEqual": false
            }),
            vec![],
            true,
        );
        3
    ];
    let actual: Vec<Outcome> = rewritten_in_each(&json!({
        "minimum": 1,
        "exclusiveMinimum": true,
        "maximum": 5,
        "exclusiveMaximum": true
    }));
    assert_eq!(expected, actual);
}

#[test]
fn inclusive_bounds_drop_the_exclusive_keywords() {
    let expected: Vec<Outcome> = vec![(json!({"minimum": 1, "maximum": 5}), vec![], true); 3];
    let actual: Vec<Outcome> = rewritten_in_each(&json!({
        "minimum": 1,
        "exclusiveMinimum": false,
        "maximum": 5,
        "exclusiveMaximum": false
    }));
    assert_eq!(expected, actual);
}

#[test]
fn bounds_accept_what_draft_04_does() {
    let body: Value =
        json!({"minimum": 1, "exclusiveMinimum": true, "maximum": 5, "exclusiveMaximum": false});
    let instances: Vec<Value> = vec![json!(0), json!(1), json!(1.5), json!(5), json!(6)];
    let (expected, actual): (Vec<Vec<bool>>, Vec<Vec<bool>>) =
        expected_and_actual(&body, &instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_power_of_ten_divisor_is_max_decimal_in_drafts_00_and_01_and_divisible_by_in_draft_02() {
    let expected: Vec<Outcome> = vec![
        (json!({"maxDecimal": 2}), vec![], true),
        (json!({"maxDecimal": 2}), vec![], true),
        (json!({"divisibleBy": 0.01}), vec![], true),
    ];
    let actual: Vec<Outcome> = rewritten_in_each(&json!({"multipleOf": 0.01}));
    assert_eq!(expected, actual);
}

#[test]
fn an_integer_divisor_of_one_is_zero_decimal_places() {
    let expected: Vec<Value> = vec![
        json!({"type": "number", "maxDecimal": 0}),
        json!({"type": "number", "maxDecimal": 0}),
        json!({"type": "number", "divisibleBy": 1}),
    ];
    let actual: Vec<Value> = rewritten_in_each(&json!({"type": "number", "multipleOf": 1}))
        .into_iter()
        .map(|(document, _, _): Outcome| document)
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn decimal_places_reads_the_divisor_as_written() {
    let expected: Vec<Option<u64>> = vec![
        Some(0),
        Some(0),
        Some(1),
        Some(3),
        Some(7),
        None,
        None,
        None,
        None,
    ];
    let actual: Vec<Option<u64>> = [
        json!(1),
        json!(1.0),
        json!(0.1),
        json!(0.001),
        json!(1e-7),
        json!(10),
        json!(0.2),
        json!(3),
        json!("1"),
    ]
    .iter()
    .map(decimal_places)
    .collect();
    assert_eq!(expected, actual);
}

#[test]
fn decimal_places_compares_the_divisor_by_value() {
    let expected: Vec<Option<u64>> = vec![Some(0), Some(1), Some(1), Some(2), None, None, None];
    let actual: Vec<Option<u64>> = ["10e-1", "100e-3", "0.10", "0.0100", "1e2", "20e-1", "0"]
        .iter()
        .map(|text: &&str| decimal_places(&serde_json::from_str(text).expect("number")))
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn a_divisor_that_is_no_power_of_ten_is_unrepresentable_in_drafts_00_and_01() {
    let expected: Vec<Outcome> = vec![
        (
            json!({}),
            vec![unrepresentable(TargetDialect::Draft00, "multipleOf", "")],
            true,
        ),
        (
            json!({}),
            vec![unrepresentable(TargetDialect::Draft01, "multipleOf", "")],
            true,
        ),
        (json!({"divisibleBy": 3}), vec![], true),
    ];
    let actual: Vec<Outcome> = rewritten_in_each(&json!({"multipleOf": 3}));
    assert_eq!(expected, actual);
}

#[test]
fn divisors_accept_what_draft_04_does() {
    let body: Value = json!({"properties": {"a": {"multipleOf": 0.01}, "b": {"multipleOf": 1}}});
    let instances: Vec<Value> = vec![
        json!({"a": 1.25, "b": 2}),
        json!({"a": 1.255}),
        json!({"b": 2.5}),
    ];
    let (expected, actual): (Vec<Vec<bool>>, Vec<Vec<bool>>) =
        expected_and_actual(&body, &instances);
    assert_eq!(expected, actual);
}

// --- `uniqueItems` ---

#[test]
fn unique_items_is_unrepresentable_in_drafts_00_and_01() {
    let expected: Vec<Outcome> = vec![
        (
            json!({"type": "array"}),
            vec![unrepresentable(TargetDialect::Draft00, "uniqueItems", "")],
            true,
        ),
        (
            json!({"type": "array"}),
            vec![unrepresentable(TargetDialect::Draft01, "uniqueItems", "")],
            true,
        ),
        (json!({"type": "array", "uniqueItems": true}), vec![], true),
    ];
    let actual: Vec<Outcome> = rewritten_in_each(&json!({"type": "array", "uniqueItems": true}));
    assert_eq!(expected, actual);
}

#[test]
fn unique_items_false_is_dropped_in_drafts_00_and_01() {
    let expected: Vec<Outcome> = vec![
        (json!({}), vec![], true),
        (json!({}), vec![], true),
        (json!({"uniqueItems": false}), vec![], true),
    ];
    let actual: Vec<Outcome> = rewritten_in_each(&json!({"uniqueItems": false}));
    assert_eq!(expected, actual);
}

// --- `not` ---

#[test]
fn not_of_types_becomes_disallow() {
    let expected: Vec<Vec<Outcome>> = vec![
        vec![
            (json!({"disallow": ["any"]}), vec![], true),
            (json!({"disallow": ["string"]}), vec![], true),
            (json!({"disallow": ["string", "null"]}), vec![], true),
        ];
        3
    ];
    let actual: Vec<Vec<Outcome>> = DRAFTS
        .iter()
        .map(|dialect: &TargetDialect| {
            [
                json!({"not": {}}),
                json!({"not": {"type": "string"}}),
                json!({"not": {"type": ["string", "null"]}}),
            ]
            .into_iter()
            .map(|body: Value| rewritten(*dialect, body))
            .collect()
        })
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn not_of_types_with_annotations_becomes_disallow() {
    let expected: Vec<Outcome> = vec![(json!({"disallow": ["string"]}), vec![], true); 3];
    let actual: Vec<Outcome> = rewritten_in_each(&json!({"not": {
        "type": "string",
        "title": "x",
        "description": "y",
        "default": "z",
        "examples": ["w"],
        "$comment": "v"
    }}));
    assert_eq!(expected, actual);
}

#[test]
fn not_of_more_than_types_is_unrepresentable() {
    let expected: Vec<Vec<ReverseCodeGenError>> = DRAFTS
        .iter()
        .map(|dialect: &TargetDialect| vec![unrepresentable(*dialect, "not", "/properties/a")])
        .collect();
    let actual: Vec<Vec<ReverseCodeGenError>> = rewritten_in_each(&json!({
        "properties": {"a": {"not": {"type": "string", "minLength": 1}}},
        "required": ["a"]
    }))
    .into_iter()
    .map(|(_, errors, _): Outcome| errors)
    .collect();
    assert_eq!(expected, actual);
}

#[test]
fn disallowed_types_accept_what_draft_04_does() {
    let body: Value = json!({"properties": {"a": {"not": {"type": ["string", "null"]}}}});
    let instances: Vec<Value> = vec![
        json!({"a": 1}),
        json!({"a": "x"}),
        json!({"a": null}),
        json!({}),
    ];
    let (expected, actual): (Vec<Vec<bool>>, Vec<Vec<bool>>) =
        expected_and_actual(&body, &instances);
    assert_eq!(expected, actual);
}

// --- tuples: `additionalItems` ---

#[test]
fn additional_items_of_an_array_become_additional_properties() {
    let expected: Vec<Outcome> = vec![
        (
            json!({
                "type": "array",
                "items": [{"type": "string"}],
                "additionalProperties": false
            }),
            vec![],
            true,
        );
        3
    ];
    let actual: Vec<Outcome> = rewritten_in_each(&json!({
        "type": "array",
        "items": [{"type": "string"}],
        "additionalItems": false
    }));
    assert_eq!(expected, actual);
}

#[test]
fn a_ref_into_additional_items_names_additional_properties() {
    let expected: Vec<Value> = vec![
        json!({"$ref": "#additionalProperties"}),
        json!({"$ref": "#additionalProperties"}),
        json!({"$ref": "#additionalProperties"}),
    ];
    let actual: Vec<Value> = rewritten_in_each(&json!({
        "type": "array",
        "items": [{"$ref": "#/additionalItems"}],
        "additionalItems": {"type": "string"}
    }))
    .into_iter()
    .map(|(document, _, _): Outcome| document["items"][0].clone())
    .collect();
    assert_eq!(expected, actual);
}

#[test]
fn tuples_accept_what_draft_04_does() {
    let body: Value = json!({
        "type": "array",
        "items": [{"type": "string"}],
        "additionalItems": {"type": "integer"}
    });
    let instances: Vec<Value> = vec![
        json!([]),
        json!(["a"]),
        json!(["a", 1]),
        json!(["a", "b"]),
        json!([1]),
    ];
    let (expected, actual): (Vec<Vec<bool>>, Vec<Vec<bool>>) =
        expected_and_actual(&body, &instances);
    assert_eq!(expected, actual);
}

#[test]
fn additional_items_of_an_object_are_dropped() {
    let expected: Vec<Outcome> = vec![(json!({"type": "object", "items": [{}]}), vec![], true); 3];
    let actual: Vec<Outcome> = rewritten_in_each(&json!({
        "type": "object",
        "items": [{}],
        "additionalItems": false
    }));
    assert_eq!(expected, actual);
}

#[test]
fn additional_items_the_same_as_additional_properties_are_dropped() {
    let expected: Vec<Outcome> = vec![
        (
            json!({"items": [{}], "additionalProperties": false}),
            vec![],
            true
        );
        3
    ];
    let actual: Vec<Outcome> = rewritten_in_each(&json!({
        "items": [{}],
        "additionalItems": false,
        "additionalProperties": false
    }));
    assert_eq!(expected, actual);
}

#[test]
fn additional_items_without_an_items_array_are_dropped() {
    let expected: Vec<Outcome> = vec![(json!({"items": {}}), vec![], true); 3];
    let actual: Vec<Outcome> = rewritten_in_each(&json!({"items": {}, "additionalItems": false}));
    assert_eq!(expected, actual);
}

#[test]
fn additional_items_beside_other_types_are_unrepresentable() {
    let expected: Vec<Vec<ReverseCodeGenError>> = DRAFTS
        .iter()
        .map(|dialect: &TargetDialect| vec![unrepresentable(*dialect, "additionalItems", "")])
        .collect();
    let actual: Vec<Vec<ReverseCodeGenError>> =
        rewritten_in_each(&json!({"items": [{}], "additionalItems": false}))
            .into_iter()
            .map(|(_, errors, _): Outcome| errors)
            .collect();
    assert_eq!(expected, actual);
}

#[test]
fn closed_properties_beside_a_tuple_of_any_type_are_unrepresentable() {
    let expected: Vec<Vec<ReverseCodeGenError>> = DRAFTS
        .iter()
        .map(|dialect: &TargetDialect| vec![unrepresentable(*dialect, "additionalProperties", "")])
        .collect();
    let actual: Vec<Vec<ReverseCodeGenError>> =
        rewritten_in_each(&json!({"items": [{}], "additionalProperties": false}))
            .into_iter()
            .map(|(_, errors, _): Outcome| errors)
            .collect();
    assert_eq!(expected, actual);
}

#[test]
fn closed_properties_beside_a_tuple_of_arrays_are_dropped() {
    let expected: Vec<Outcome> = vec![(json!({"type": "array", "items": [{}]}), vec![], true); 3];
    let actual: Vec<Outcome> = rewritten_in_each(&json!({
        "type": "array",
        "items": [{}],
        "additionalProperties": false
    }));
    assert_eq!(expected, actual);
}

#[test]
fn closed_properties_beside_a_tuple_of_arrays_accept_what_draft_04_does() {
    let body: Value = json!({"type": "array", "items": [{}], "additionalProperties": false});
    let instances: Vec<Value> = vec![json!([]), json!([1]), json!([1, 2]), json!({})];
    let (expected, actual): (Vec<Vec<bool>>, Vec<Vec<bool>>) =
        expected_and_actual(&body, &instances);
    assert_eq!(expected, actual);
}

// --- `$ref` fragments ---

#[test]
fn a_ref_into_a_moved_schema_names_its_new_position_in_each_drafts_form() {
    let expected: Vec<Outcome> = vec![
        (
            json!({"type": [{"type": "string"}, {"$ref": "#type.0"}]}),
            vec![],
            true,
        ),
        (
            json!({"type": [{"type": "string"}, {"$ref": "#type.0"}]}),
            vec![],
            true,
        ),
        (
            json!({"type": [{"type": "string"}, {"$ref": "#type/0"}]}),
            vec![],
            true,
        ),
    ];
    let actual: Vec<Outcome> =
        rewritten_in_each(&json!({"anyOf": [{"type": "string"}, {"$ref": "#/anyOf/0"}]}));
    assert_eq!(expected, actual);
}

#[test]
fn a_ref_to_the_root_stays_the_empty_fragment() {
    let expected: Vec<Value> = vec![json!({"$ref": "#"}); 3];
    let actual: Vec<Value> = rewritten_in_each(&json!({"items": {"$ref": "#"}}))
        .into_iter()
        .map(|(document, _, _): Outcome| document["items"].clone())
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn a_delimiter_in_a_name_is_percent_encoded() {
    let expected: Vec<Value> = vec![
        json!([{"$ref": "#definitions.a%2Eb"}, {"$ref": "#definitions.c/d"}]),
        json!([{"$ref": "#definitions.a%2Eb"}, {"$ref": "#definitions.c/d"}]),
        json!([{"$ref": "#definitions/a.b"}, {"$ref": "#definitions/c%2Fd"}]),
    ];
    let actual: Vec<Value> = rewritten_in_each(&json!({
        "definitions": {"a.b": {"type": "string"}, "c/d": {"type": "null"}},
        "items": [{"$ref": "#/definitions/a.b"}, {"$ref": "#/definitions/c~1d"}]
    }))
    .into_iter()
    .map(|(document, _, _): Outcome| document["items"].clone())
    .collect();
    assert_eq!(expected, actual);
}

#[test]
fn encoded_refs_accept_what_draft_04_does() {
    let body: Value = json!({
        "definitions": {"a.b": {"type": "string"}, "c/d": {"type": "null"}},
        "type": "array",
        "items": [{"$ref": "#/definitions/a.b"}, {"$ref": "#/definitions/c~1d"}]
    });
    let instances: Vec<Value> = vec![json!(["x", null]), json!([1, null]), json!(["x", "y"])];
    let (expected, actual): (Vec<Vec<bool>>, Vec<Vec<bool>>) =
        expected_and_actual(&body, &instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_ref_through_an_empty_name_is_unrepresentable() {
    let expected: Vec<Vec<ReverseCodeGenError>> = DRAFTS
        .iter()
        .map(|dialect: &TargetDialect| vec![unrepresentable(*dialect, "$ref", "/items")])
        .collect();
    let actual: Vec<Vec<ReverseCodeGenError>> = rewritten_in_each(&json!({
        "definitions": {"": {"type": "string"}},
        "items": {"$ref": "#/definitions/"}
    }))
    .into_iter()
    .map(|(_, errors, _): Outcome| errors)
    .collect();
    assert_eq!(expected, actual);
}

#[test]
fn a_ref_into_another_document_with_a_fragment_is_unrepresentable() {
    let expected: Vec<Vec<ReverseCodeGenError>> = DRAFTS
        .iter()
        .map(|dialect: &TargetDialect| vec![unrepresentable(*dialect, "$ref", "/items/0")])
        .collect();
    let actual: Vec<Vec<ReverseCodeGenError>> = rewritten_in_each(&json!({
        "items": [
            {"$ref": "https://example.com/a.json#/definitions/A"},
            {"$ref": "https://example.com/a.json"},
            {"$ref": "https://example.com/a.json#"}
        ]
    }))
    .into_iter()
    .map(|(_, errors, _): Outcome| errors)
    .collect();
    assert_eq!(expected, actual);
}

// --- what drafts 00 to 02 cannot express ---

#[test]
fn pattern_properties_are_unrepresentable() {
    let expected: Vec<Vec<ReverseCodeGenError>> = DRAFTS
        .iter()
        .map(|dialect: &TargetDialect| vec![unrepresentable(*dialect, "patternProperties", "")])
        .collect();
    let actual: Vec<Vec<ReverseCodeGenError>> = rewritten_in_each(&json!({
        "required": ["a"],
        "patternProperties": {"^x": {}},
        "additionalProperties": false
    }))
    .into_iter()
    .map(|(_, errors, _): Outcome| errors)
    .collect();
    assert_eq!(expected, actual);
}

#[test]
fn empty_pattern_properties_are_dropped() {
    let expected: Vec<Outcome> = vec![(json!({}), vec![], true); 3];
    let actual: Vec<Outcome> = rewritten_in_each(&json!({"patternProperties": {}}));
    assert_eq!(expected, actual);
}

#[test]
fn property_counts_and_an_embedded_schema_uri_are_unrepresentable() {
    let expected: Vec<Vec<ReverseCodeGenError>> = DRAFTS
        .iter()
        .map(|dialect: &TargetDialect| {
            vec![
                unrepresentable(*dialect, "minProperties", ""),
                unrepresentable(*dialect, "maxProperties", ""),
                unrepresentable(*dialect, "$schema", "/items"),
            ]
        })
        .collect();
    let actual: Vec<Vec<ReverseCodeGenError>> = rewritten_in_each(&json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "minProperties": 1,
        "maxProperties": 2,
        "items": {"$schema": "http://json-schema.org/draft-04/schema#"}
    }))
    .into_iter()
    .map(|(_, errors, _): Outcome| errors)
    .collect();
    assert_eq!(expected, actual);
}

#[test]
fn the_root_schema_uri_is_dropped() {
    let expected: Vec<Outcome> = vec![(json!({"type": "string"}), vec![], true); 3];
    let actual: Vec<Outcome> = rewritten_in_each(&json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "type": "string"
    }));
    assert_eq!(expected, actual);
}

#[test]
fn keywords_these_drafts_read_are_unrepresentable_as_unknown_keywords() {
    let body: Value = json!({
        "optional": true,
        "requires": "a",
        "minimumCanEqual": false,
        "maxDecimal": 1,
        "divisibleBy": 2,
        "links": [],
        "readonly": true
    });
    let expected: Vec<Vec<ReverseCodeGenError>> = DRAFTS
        .iter()
        .map(|dialect: &TargetDialect| {
            let read: &[&str] = if *dialect == TargetDialect::Draft02 {
                &[
                    "optional",
                    "requires",
                    "minimumCanEqual",
                    "divisibleBy",
                    "links",
                    "readonly",
                ]
            } else {
                &[
                    "optional",
                    "requires",
                    "minimumCanEqual",
                    "maxDecimal",
                    "links",
                    "readonly",
                ]
            };
            read.iter()
                .map(|keyword: &&str| unrepresentable(*dialect, keyword, ""))
                .collect()
        })
        .collect();
    let actual: Vec<Vec<ReverseCodeGenError>> = rewritten_in_each(&body)
        .into_iter()
        .map(|(_, errors, _): Outcome| errors)
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn a_plain_name_id_is_unrepresentable() {
    let expected: Vec<Vec<ReverseCodeGenError>> = DRAFTS
        .iter()
        .map(|dialect: &TargetDialect| vec![unrepresentable(*dialect, "id", "")])
        .collect();
    let actual: Vec<Vec<ReverseCodeGenError>> = rewritten_in_each(&json!({"id": "#a"}))
        .into_iter()
        .map(|(_, errors, _): Outcome| errors)
        .collect();
    assert_eq!(expected, actual);
}

#[test]
fn ipv4_is_ip_address_and_hostname_stays() {
    let expected: Vec<Outcome> = vec![
        (
            json!({"properties": {
                "a": {"format": "ip-address", "optional": true},
                "b": {"format": "hostname", "optional": true}
            }}),
            vec![],
            true,
        );
        3
    ];
    let actual: Vec<Outcome> = rewritten_in_each(&json!({"properties": {
        "a": {"format": "ipv4"},
        "b": {"format": "hostname"}
    }}));
    assert_eq!(expected, actual);
}

#[test]
fn combinators_rewrite_as_in_draft_03() {
    let expected: Vec<Outcome> = vec![
        (
            json!({
                "extends": [{"type": "object"}, {"type": [{"type": "string"}, {"type": "null"}]}],
                "type": [{"type": "number"}, {"type": "array"}]
            }),
            vec![],
            true,
        );
        3
    ];
    let actual: Vec<Outcome> = rewritten_in_each(&json!({
        "allOf": [{"type": "object"}],
        "anyOf": [{"type": "string"}, {"type": "null"}],
        "oneOf": [{"type": "number"}, {"type": "array"}]
    }));
    assert_eq!(expected, actual);
}
