//! What each keyword of drafts 0 to 2 accepts and rejects, section by section of their text.
//!
//! Sections are numbered as in drafts 0 and 1 (draft-zyp-json-schema-00 and -01), whose texts are
//! the same. Draft 2 (draft-zyp-json-schema-02) adds `uniqueItems` as §5.13, so its later sections
//! of §5 are numbered one higher.

use json_schema_rs::{
    CompiledSchema, JsonSchemaSettings, Registry, Schema, SpecVersion, ValidationError, validate,
};
use serde_json::{Value, json};

const DRAFTS: [u8; 3] = [0, 1, 2];

/// The number of each draft, and what a `$ref` of it puts between the names of its fragment.
const DELIMITERS: [(u8, char); 3] = [(0, '.'), (1, '.'), (2, '/')];

const DRAFT3: &str = "http://json-schema.org/draft-03/schema#";
const DRAFT4: &str = "http://json-schema.org/draft-04/schema#";

/// A schema without its `$schema`, and instances with whether it accepts them.
type Rule = (Value, Vec<(Value, bool)>);

/// A document, an instance, and whether the document read by [`Schema::new_from_serde_value`],
/// by serde alone, and written back out and read again accepts it.
type Verdict = (Value, Value, [bool; 3]);

/// The `$schema` of `draft`.
fn uri(draft: u8) -> String {
    format!("http://json-schema.org/draft-0{draft}/schema#")
}

/// `schema` with the `$schema` of `draft`.
fn in_draft(draft: u8, mut schema: Value) -> Value {
    schema["$schema"] = json!(uri(draft));
    schema
}

fn parsed(document: &Value) -> Schema {
    Schema::new_from_serde_value(document, &JsonSchemaSettings::default())
        .unwrap_or_else(|errors| panic!("{document}: {errors}"))
}

/// Asserts that each of `drafts` gives every verdict of `rules`.
fn assert_rules(drafts: &[u8], rules: &[Rule]) {
    let mut expected: Vec<Verdict> = Vec::new();
    let mut actual: Vec<Verdict> = Vec::new();
    for (draft, (schema, instances)) in drafts
        .iter()
        .flat_map(|draft: &u8| rules.iter().map(move |rule: &Rule| (*draft, rule)))
    {
        let document: Value = in_draft(draft, schema.clone());
        let parsed: Schema = parsed(&document);
        let written: Value = serde_json::to_value(&parsed).expect("it serializes");
        let schemas: [Schema; 3] = [
            parsed,
            serde_json::from_value(document.clone()).expect("serde reads it"),
            self::parsed(&written),
        ];
        for (instance, valid) in instances {
            expected.push((document.clone(), instance.clone(), [*valid; 3]));
            actual.push((
                document.clone(),
                instance.clone(),
                [0, 1, 2].map(|index: usize| validate(&schemas[index], instance).is_ok()),
            ));
        }
    }
    assert_eq!(expected, actual);
}

/// The location and message of each error of `document` on `instance`.
fn errors(document: &Value, instance: &Value) -> Vec<(String, String)> {
    let schema: Schema = parsed(document);
    let registry: Registry<'_> = Registry::new(&schema).expect("registry");
    let compiled: CompiledSchema = CompiledSchema::new(&registry).expect("it compiles");
    compiled
        .iter_errors(instance)
        .map(|error: ValidationError| (error.keyword_location().to_string(), error.to_string()))
        .collect()
}

/// §5.1 `type`: a name, a union of names and schemas; an unknown name may mean any value.
#[test]
fn type_names_and_unions() {
    let all: Vec<(Value, bool)> = [json!(null), json!(1), json!("a"), json!([]), json!({})]
        .map(|instance: Value| (instance, true))
        .to_vec();
    assert_rules(
        &DRAFTS,
        &[
            (
                json!({"type": "string"}),
                vec![(json!("a"), true), (json!(1), false)],
            ),
            (
                json!({"type": "number"}),
                vec![(json!(1.5), true), (json!("1"), false)],
            ),
            (
                json!({"type": "integer"}),
                vec![(json!(1), true), (json!(1.5), false), (json!("1"), false)],
            ),
            (
                json!({"type": "boolean"}),
                vec![(json!(false), true), (json!(0), false)],
            ),
            (
                json!({"type": "object"}),
                vec![(json!({}), true), (json!([]), false)],
            ),
            (
                json!({"type": "array"}),
                vec![(json!([]), true), (json!({}), false)],
            ),
            (
                json!({"type": "null"}),
                vec![(json!(null), true), (json!(false), false)],
            ),
            (json!({"type": "any"}), all.clone()),
            (json!({"type": "custom"}), all.clone()),
            (json!({"type": ["string", "custom"]}), all.clone()),
            (json!({"type": ["string", "any"]}), all),
            (
                json!({"type": ["string", "number"]}),
                vec![(json!("a"), true), (json!(1), true), (json!(null), false)],
            ),
            (
                json!({"type": ["string", {"type": "number", "minimum": 3}]}),
                vec![
                    (json!("a"), true),
                    (json!(3), true),
                    (json!(2), false),
                    (json!(null), false),
                ],
            ),
            (
                json!({"type": []}),
                vec![(json!(null), false), (json!(1), false)],
            ),
        ],
    );
}

/// §5.1: a number written with a fraction is a floating-point number, not an integer.
#[test]
fn an_integer_is_written_without_a_fraction() {
    assert_rules(
        &DRAFTS,
        &[
            (json!({"type": "integer"}), vec![(json!(1.0), false)]),
            (
                json!({"type": ["integer", "string"]}),
                vec![(json!(1), true), (json!(1.0), false)],
            ),
        ],
    );
}

/// §5.2 `properties`, §5.4 `optional`: a property is required unless it says `"optional": true`.
#[test]
fn properties_are_required_unless_optional() {
    assert_rules(
        &DRAFTS,
        &[
            (
                json!({"properties": {"a": {"type": "string"}}}),
                vec![
                    (json!({"a": "x"}), true),
                    (json!({"a": "x", "b": 1}), true),
                    (json!({"a": 1}), false),
                    (json!({}), false),
                    (json!([]), true),
                    (json!(1), true),
                ],
            ),
            (
                json!({"properties": {"a": {"type": "string", "optional": true}}}),
                vec![
                    (json!({"a": "x"}), true),
                    (json!({"a": 1}), false),
                    (json!({}), true),
                ],
            ),
            (
                json!({"properties": {"a": {"optional": false}, "b": {"optional": true}}}),
                vec![
                    (json!({"a": null}), true),
                    (json!({"b": 1}), false),
                    (json!({}), false),
                ],
            ),
            // `optional` says something only of a property.
            (
                json!({"optional": true, "type": "string"}),
                vec![(json!(1), false)],
            ),
            (
                json!({"extends": {"properties": {"a": {}}}, "properties": {"a": {"optional": true}}}),
                vec![(json!({}), false), (json!({"a": 1}), true)],
            ),
        ],
    );
}

/// §5.4 with §6.1 (`"rel": "full"`: the target replaces the schema): what is behind the `$ref` says
/// whether the property is optional, and what is beside it says nothing.
#[test]
fn a_property_behind_a_ref_is_optional_as_the_schema_behind_it_says() {
    for (draft, delimiter) in DELIMITERS {
        let to = |name: &str| json!({"$ref": format!("#definitions{delimiter}{name}")});
        let document = |property: Value| {
            json!({
                "properties": {"a": property},
                "definitions": {
                    "required": {"type": "string"},
                    "optional": {"type": "string", "optional": true},
                    "chain": to("optional"),
                },
            })
        };
        let mut beside: Value = to("required");
        beside["optional"] = json!(true);
        assert_rules(
            &[draft],
            &[
                (
                    document(to("required")),
                    vec![
                        (json!({"a": "x"}), true),
                        (json!({"a": 1}), false),
                        (json!({}), false),
                    ],
                ),
                (
                    document(to("optional")),
                    vec![(json!({}), true), (json!({"a": 1}), false)],
                ),
                (
                    document(to("chain")),
                    vec![(json!({}), true), (json!({"a": 1}), false)],
                ),
                (document(beside), vec![(json!({}), false)]),
            ],
        );
    }
}

/// §5.24 (draft 2: §5.25) `extends`: a property inherits the `optional` it does not have itself, as
/// draft 2's hyper-schema does from `schema`, and every `requires`.
#[test]
fn a_property_inherits_optional_and_requires() {
    for (draft, delimiter) in DELIMITERS {
        let to = |name: &str| json!({"$ref": format!("#definitions{delimiter}{name}")});
        let document = |property: Value| {
            json!({
                "properties": {"a": property},
                "definitions": {
                    "needs_b": {"requires": "b"},
                    "optional": {"optional": true},
                    "inherits": {"extends": [{}, to("optional")]},
                    "required": {"optional": false},
                    "extended_required": {"optional": false, "extends": {}},
                },
            })
        };
        let none = |valid: bool| vec![(json!({}), valid)];
        assert_rules(
            &[draft],
            &[
                (document(json!({"extends": {"optional": true}})), none(true)),
                (document(json!({"extends": {"type": "any"}})), none(false)),
                (document(json!({"extends": []})), none(false)),
                (document(json!({"extends": to("inherits")})), none(true)),
                (document(to("inherits")), none(true)),
                (
                    document(json!({"extends": to("optional"), "optional": false})),
                    none(false),
                ),
                (
                    document(json!({"extends": to("required"), "optional": true})),
                    none(true),
                ),
                (
                    document(json!({"extends": [to("optional"), to("required")]})),
                    none(false),
                ),
                // The same base, below one that says so itself and on its own.
                (
                    document(json!({"extends": [
                        {"optional": true, "extends": to("extended_required")},
                        to("extended_required"),
                    ]})),
                    none(false),
                ),
                (
                    document(json!({"extends": [{}, to("needs_b")], "requires": "c"})),
                    vec![
                        (json!({"a": 1, "b": 1, "c": 1}), true),
                        (json!({"a": 1, "b": 1}), false),
                        (json!({"a": 1, "c": 1}), false),
                    ],
                ),
                (
                    document(json!({"extends": {"requires": {"properties": {"b": {}}}}})),
                    vec![(json!({"a": 1, "b": 1}), true), (json!({"a": 1}), false)],
                ),
            ],
        );
    }
}

/// A name a member requires itself and through what it extends is missing once.
#[test]
fn a_name_required_twice_is_reported_once() {
    let base: Value = json!({"optional": true, "requires": "b"});
    let member: Value = json!({"extends": [base, base], "optional": true, "requires": "b"});
    let cases: [(Value, &str); 2] = [
        (
            json!({"properties": {"a": member}}),
            "/properties/a/requires",
        ),
        (
            json!({"additionalProperties": member}),
            "/additionalProperties/requires",
        ),
    ];
    let expected: Vec<Vec<String>> = vec![
        cases
            .iter()
            .map(|(_, location)| (*location).to_string())
            .collect();
        DRAFTS.len()
    ];
    let actual: Vec<Vec<String>> = DRAFTS
        .map(|draft: u8| {
            cases
                .iter()
                .flat_map(|(schema, _)| errors(&in_draft(draft, schema.clone()), &json!({"a": 1})))
                .map(|(location, _)| location)
                .collect()
        })
        .to_vec();
    assert_eq!(expected, actual);
}

/// A `requires` is compiled once, however many objects have a member it is asked by.
#[test]
fn a_chain_of_requires_compiles_in_linear_size() {
    let to = |level: usize| json!({"$ref": format!("#definitions/level{level}")});
    let definitions: serde_json::Map<String, Value> = (0..40)
        .map(|level: usize| {
            let next: Value = to((level + 1) % 40);
            (
                format!("level{level}"),
                json!({"optional": true, "requires": {"properties": {"a": next, "b": next}}}),
            )
        })
        .collect();
    assert_rules(
        &[2],
        &[(
            json!({"properties": {"c": to(0)}, "definitions": definitions}),
            vec![(json!({"c": 1}), true), (json!({"c": 1, "d": 2}), true)],
        )],
    );
}

/// Draft-2 objects whose members share inherited `requires`, by a chain, a diamond and a loop, each
/// with the locations of the errors of an object that has the members only.
fn members_sharing_requires() -> Vec<(Value, Vec<&'static str>)> {
    let to = |name: &str| json!({"$ref": format!("#definitions/{name}")});
    let document = |members: Value, definitions: Value| {
        in_draft(
            2,
            json!({"properties": members, "definitions": definitions}),
        )
    };
    let chain: Value = json!({
        "start": to("middle"),
        "middle": {"optional": true, "requires": "x", "extends": to("end")},
        "end": {"optional": true, "requires": "y"}
    });
    let diamond: Value = json!({
        "top": {"optional": true, "extends": [to("left"), to("right")]},
        "left": {"requires": "x", "extends": to("bottom")},
        "right": {"requires": "y", "extends": to("bottom")},
        "bottom": {"requires": "z"}
    });
    let circle: Value = json!({
        "one": {"optional": true, "requires": "x", "extends": [{}, to("two")]},
        "two": {"requires": "y", "extends": to("one")}
    });
    vec![
        (
            document(
                json!({"a": to("start"), "b": to("start"), "c": {"extends": to("start")}}),
                chain.clone(),
            ),
            vec![
                "/properties/a/$ref/$ref/requires",
                "/properties/a/$ref/$ref/allOf/0/$ref/requires",
                "/properties/b/$ref/$ref/requires",
                "/properties/b/$ref/$ref/allOf/0/$ref/requires",
                "/properties/c/allOf/0/$ref/$ref/requires",
                "/properties/c/allOf/0/$ref/$ref/allOf/0/$ref/requires",
            ],
        ),
        (
            document(
                json!({"a": to("middle"), "b": to("start"), "c": to("end")}),
                chain,
            ),
            vec![
                "/properties/a/$ref/requires",
                "/properties/a/$ref/allOf/0/$ref/requires",
                "/properties/b/$ref/$ref/requires",
                "/properties/b/$ref/$ref/allOf/0/$ref/requires",
                "/properties/c/$ref/requires",
            ],
        ),
        (
            document(
                json!({
                    "a": to("top"),
                    "b": {"requires": "w", "extends": to("top")},
                    "c": {"extends": [to("bottom"), to("top")]}
                }),
                diamond,
            ),
            vec![
                "/properties/a/$ref/allOf/0/$ref/requires",
                "/properties/a/$ref/allOf/0/$ref/allOf/0/$ref/requires",
                "/properties/a/$ref/allOf/1/$ref/requires",
                "/properties/b/requires",
                "/properties/b/allOf/0/$ref/allOf/0/$ref/requires",
                "/properties/b/allOf/0/$ref/allOf/0/$ref/allOf/0/$ref/requires",
                "/properties/b/allOf/0/$ref/allOf/1/$ref/requires",
                "/properties/c/allOf/0/$ref/requires",
                "/properties/c/allOf/1/$ref/allOf/0/$ref/requires",
                "/properties/c/allOf/1/$ref/allOf/1/$ref/requires",
            ],
        ),
        (
            document(
                json!({
                    "a": to("one"),
                    "b": {"optional": true, "requires": "w", "extends": to("two")}
                }),
                circle,
            ),
            vec![
                "/properties/a/$ref/allOf/1/$ref/allOf/0/$ref",
                "/properties/b/allOf/0/$ref/allOf/0/$ref/allOf/1/$ref",
                "/properties/a/$ref/requires",
                "/properties/a/$ref/allOf/1/$ref/requires",
                "/properties/b/requires",
                "/properties/b/allOf/0/$ref/requires",
                "/properties/b/allOf/0/$ref/allOf/0/$ref/requires",
            ],
        ),
    ]
}

/// Members that reach the same `requires` by the same or by different ways each name their own way,
/// in the order the schema has them: a member's own before what it extends and refers to, each
/// schema once by its first way, and a loop ends where it started.
#[test]
fn members_that_share_inherited_requires_each_name_their_way() {
    let cases: Vec<(Value, Vec<&str>)> = members_sharing_requires();
    let expected: Vec<Vec<&str>> = cases.iter().map(|(_, ways)| ways.clone()).collect();
    let actual: Vec<Vec<String>> = cases
        .iter()
        .map(|(document, _)| {
            errors(document, &json!({"a": 1, "b": 1, "c": 1}))
                .into_iter()
                .map(|(location, _)| location)
                .collect()
        })
        .collect();
    assert_eq!(expected, actual);
}

/// A member whose base extends it back has its own `requires` once, not again by way of the loop.
#[test]
fn a_member_in_a_loop_of_extends_has_its_own_requires_once() {
    let expected: Vec<(u8, Vec<(String, String)>)> = DELIMITERS
        .iter()
        .map(|(draft, delimiter)| {
            let looped: String = format!(
                "/a: $ref \"#definitions{delimiter}D\" loops back to itself without consuming the instance"
            );
            let missing: &str = "root: missing required property \"x\"";
            let errors: Vec<(String, String)> = vec![
                ("/properties/a/allOf/0/$ref/allOf/0/$ref/allOf/0/$ref".to_string(), looped),
                ("/properties/a/requires/required".to_string(), missing.to_string()),
            ];
            (*draft, errors)
        })
        .collect();
    let actual: Vec<(u8, Vec<(String, String)>)> = DELIMITERS
        .iter()
        .map(|(draft, delimiter)| {
            let document: Value = in_draft(
                *draft,
                json!({
                    "properties": {"a": {
                        "optional": true,
                        "requires": {"properties": {"x": {}}},
                        "extends": {"$ref": format!("#definitions{delimiter}D")}
                    }},
                    "definitions": {"D": {
                        "optional": true,
                        "extends": {"$ref": format!("#properties{delimiter}a")}
                    }}
                }),
            );
            (*draft, errors(&document, &json!({"a": 1})))
        })
        .collect();
    assert_eq!(expected, actual);
}

/// A `requires` that no object reads is checked too, so that no output writes a wrong one.
#[test]
fn a_requires_nothing_asks_is_checked() {
    let expected: Vec<bool> = vec![true, true];
    let actual: Vec<bool> = [
        json!({"requires": {"$ref": "#definitions.a"}, "definitions": {"a": true}}),
        json!({"requires": {"$ref": "#definitions.a"}, "definitions": {"a": {"minItems": -1}}}),
    ]
    .map(|schema: Value| {
        let schema: Schema = parsed(&in_draft(0, schema));
        let registry: Registry<'_> = Registry::new(&schema).expect("the registry builds");
        CompiledSchema::new(&registry).is_err() && registry.dereference().is_err()
    })
    .to_vec();
    assert_eq!(expected, actual);
}

/// `exclusiveMinimum` is a keyword of draft 3 on: no output makes a bound of it.
#[test]
fn outputs_make_no_bound_of_a_later_drafts_keyword() {
    let expected: Value = in_draft(1, json!({"exclusiveMinimum": 0}));
    let schema: Schema = parsed(&expected);
    let registry: Registry<'_> = Registry::new(&schema).expect("the registry builds");
    let actual: Value = registry.bundle().expect("the document bundles");
    assert_eq!(expected, actual);
}

/// §5.3 `items`: one schema for every item, or a tuple, whose further items are those
/// `additionalProperties` (§5.5) allows.
#[test]
fn items_and_tuples() {
    assert_rules(
        &DRAFTS,
        &[
            (
                json!({"items": {"type": "string"}}),
                vec![
                    (json!(["a", "b"]), true),
                    (json!([]), true),
                    (json!(["a", 1]), false),
                    (json!({"0": 1}), true),
                ],
            ),
            (
                json!({"items": [{"type": "string"}, {"type": "number"}]}),
                vec![
                    (json!(["a", 1]), true),
                    (json!(["a"]), true),
                    (json!(["a", 1, null]), true),
                    (json!([1]), false),
                ],
            ),
            (
                json!({"items": [{}], "additionalProperties": false}),
                vec![
                    (json!([1]), true),
                    (json!([1, 2]), false),
                    (json!({"a": 1}), false),
                ],
            ),
            (
                json!({"items": [{}], "additionalProperties": {"type": "string"}}),
                vec![
                    (json!([1, "a"]), true),
                    (json!([1, 2]), false),
                    (json!({"a": 1}), false),
                ],
            ),
            // Only a tuple has further items.
            (
                json!({"items": {}, "additionalProperties": false}),
                vec![(json!([1, 2]), true)],
            ),
        ],
    );
}

/// §5.5 `additionalProperties`.
#[test]
fn additional_properties() {
    assert_rules(
        &DRAFTS,
        &[
            (
                json!({"properties": {"a": {"optional": true}}, "additionalProperties": false}),
                vec![
                    (json!({"a": 1}), true),
                    (json!({"b": 1}), false),
                    (json!([1]), true),
                ],
            ),
            (
                json!({"properties": {"a": {}}, "additionalProperties": {"type": "string"}}),
                vec![
                    (json!({"a": 1, "b": "x"}), true),
                    (json!({"a": 1, "b": 1}), false),
                ],
            ),
            (
                json!({"additionalProperties": true}),
                vec![(json!({"b": 1}), true)],
            ),
        ],
    );
}

/// §5.6 `requires`: when the property is there, the object holding it must hold the property named,
/// or be valid by the schema.
#[test]
fn requires() {
    let optional: Value = json!({"optional": true});
    assert_rules(
        &DRAFTS,
        &[
            (
                json!({"properties": {"a": {"optional": true, "requires": "b"}, "b": optional}}),
                vec![
                    (json!({"a": 1, "b": 2}), true),
                    (json!({"a": 1}), false),
                    (json!({"b": 2}), true),
                    (json!({}), true),
                    (json!("a"), true),
                ],
            ),
            (
                json!({"properties": {"a": {
                    "optional": true,
                    "requires": {"properties": {"b": {"type": "number"}, "c": optional}},
                }}}),
                vec![
                    (json!({"a": 1, "b": 2}), true),
                    (json!({"a": 1, "b": "x"}), false),
                    (json!({"a": 1}), false),
                    (json!({"b": "x"}), true),
                ],
            ),
            // The schema of an additional property is a property's too.
            (
                json!({"additionalProperties": {"requires": "b"}}),
                vec![
                    (json!({"a": 1}), false),
                    (json!({"a": 1, "b": 1}), true),
                    (json!({}), true),
                ],
            ),
            // An item is in an array, which has no properties to name.
            (
                json!({"items": {"requires": "b"}}),
                vec![(json!([1]), true)],
            ),
            (
                json!({"requires": "b"}),
                vec![(json!({}), true), (json!({"a": 1}), true)],
            ),
        ],
    );
}

#[test]
fn requires_behind_a_ref() {
    for (draft, delimiter) in DELIMITERS {
        let to: String = format!("#definitions{delimiter}x");
        assert_rules(
            &[draft],
            &[
                (
                    json!({
                        "properties": {"a": {"$ref": to}},
                        "definitions": {"x": {"optional": true, "requires": "b"}},
                    }),
                    vec![
                        (json!({"a": 1}), false),
                        (json!({"a": 1, "b": 1}), true),
                        (json!({}), true),
                    ],
                ),
                (
                    json!({
                        "properties": {"a": {"optional": true, "requires": {"$ref": to}}},
                        "definitions": {"x": {"properties": {"b": {}}}},
                    }),
                    vec![(json!({"a": 1}), false), (json!({"a": 1, "b": 1}), true)],
                ),
            ],
        );
    }
}

/// §5.7 to §5.10 `minimum`, `maximum`, `minimumCanEqual` and `maximumCanEqual`.
#[test]
fn bounds() {
    assert_rules(
        &DRAFTS,
        &[
            (
                json!({"minimum": 2}),
                vec![(json!(2), true), (json!(1.5), false), (json!("a"), true)],
            ),
            (
                json!({"maximum": 2}),
                vec![(json!(2), true), (json!(2.5), false), (json!("aaa"), true)],
            ),
            (
                json!({"minimum": 2, "minimumCanEqual": false}),
                vec![(json!(3), true), (json!(2), false), (json!([]), true)],
            ),
            (
                json!({"maximum": 2, "maximumCanEqual": false}),
                vec![(json!(1), true), (json!(2), false), (json!(null), true)],
            ),
            (
                json!({"minimum": 2, "minimumCanEqual": true, "maximum": 2, "maximumCanEqual": true}),
                vec![(json!(2), true), (json!(1), false), (json!(3), false)],
            ),
        ],
    );
}

/// §5.11 to §5.15 `minItems`, `maxItems`, `pattern`, `maxLength` and `minLength`.
#[test]
fn counts_and_patterns() {
    assert_rules(
        &DRAFTS,
        &[
            (
                json!({"minItems": 1}),
                vec![(json!([1]), true), (json!([]), false), (json!(""), true)],
            ),
            (
                json!({"maxItems": 1}),
                vec![
                    (json!([1]), true),
                    (json!([1, 2]), false),
                    (json!("ab"), true),
                ],
            ),
            (
                json!({"pattern": "b"}),
                vec![(json!("abc"), true), (json!("ac"), false), (json!(1), true)],
            ),
            (
                json!({"maxLength": 1}),
                vec![
                    (json!("a"), true),
                    (json!("ab"), false),
                    // A length is counted in characters, not in bytes.
                    (json!("\u{1f600}"), true),
                    (json!([1, 2]), true),
                ],
            ),
            (
                json!({"maxLength": -1}),
                vec![(json!(""), false), (json!(1), true)],
            ),
            (
                json!({"minLength": 1}),
                vec![(json!("a"), true), (json!(""), false), (json!([]), true)],
            ),
        ],
    );
}

/// §5.16 `enum`.
#[test]
fn enums() {
    assert_rules(
        &DRAFTS,
        &[(
            json!({"enum": [1, "a", null, {"b": [1]}]}),
            vec![
                (json!(1), true),
                (json!("a"), true),
                (json!({"b": [1]}), true),
                (json!({"b": [2]}), false),
                (json!("b"), false),
            ],
        )],
    );
    // Only draft 2's metaschema asks for distinct values.
    assert_rules(
        &[0, 1],
        &[(
            json!({"enum": [1, 1]}),
            vec![(json!(1), true), (json!(2), false)],
        )],
    );
}

/// §5.17, §5.18, §5.20 and §5.21 `title`, `description`, `contentEncoding` and `default` say nothing
/// of what is valid; neither do the hyper-schema's keywords (§6).
#[test]
fn annotations() {
    assert_rules(
        &DRAFTS,
        &[(
            json!({
                "title": "t",
                "description": "d",
                "contentEncoding": "base64",
                "default": 1,
                "links": [{"href": "{id}", "rel": "self"}],
                "fragmentResolution": "other",
                "root": true,
                "readonly": true,
                "pathStart": "http://example.com/",
                "mediaType": "image/png",
                "alternate": [{"type": "string"}],
            }),
            vec![(json!("%"), true), (json!(1), true), (json!(null), true)],
        )],
    );
}

/// §5.19 `format`: the formats of the text that have a grammar; the others accept every value.
#[test]
fn formats() {
    let checked = |format: &str, right: &str, wrong: &str| -> Rule {
        (
            json!({"format": format}),
            vec![
                (json!(right), true),
                (json!(wrong), false),
                (json!(1), true),
            ],
        )
    };
    let mut rules: Vec<Rule> = vec![
        checked("date-time", "2010-01-02T03:04:05Z", "yesterday"),
        checked("date", "2010-01-02", "2010-13-02"),
        // `hh:mm:ss`, not the RFC 3339 time that later drafts mean.
        checked("time", "08:30:06", "08:30:06Z"),
        // It names no zone, and a leap second ends any minute in some zone.
        checked("time", "08:30:60", "08:30:61"),
        checked("regex", "a+", "("),
        checked("uri", "http://example.com/", "a b"),
        checked("email", "a@example.com", "a"),
        checked("ip-address", "127.0.0.1", "127.0.0.256"),
        checked("ipv6", "::1", ":::1"),
    ];
    for format in [
        // "A CSS color", of no CSS version: later ones have more forms.
        "color",
        "utc-millisec",
        "style",
        "phone",
        "street-address",
        "locality",
        "region",
        "postal-code",
        "country",
        "image/png",
        "http://example.com/format",
        // Formats of later drafts are not in the text.
        "host-name",
        "ipv4",
        "uuid",
    ] {
        rules.push((
            json!({"format": format}),
            vec![(json!("?"), true), (json!(1), true)],
        ));
    }
    assert_rules(&DRAFTS, &rules);
}

/// §5.22 of drafts 0 and 1, `maxDecimal`: the most digits after the decimal point.
#[test]
fn max_decimal() {
    assert_rules(
        &[0, 1],
        &[
            (
                json!({"maxDecimal": 2}),
                vec![
                    (json!(1), true),
                    (json!(1.25), true),
                    (json!(1.5), true),
                    (json!(1.125), false),
                    (json!("1.125"), true),
                ],
            ),
            (
                json!({"maxDecimal": 0}),
                vec![(json!(3), true), (json!(3.5), false), (json!([]), true)],
            ),
        ],
    );
    assert_rules(
        &[2],
        &[(json!({"maxDecimal": 0}), vec![(json!(3.5), true)])],
    );
}

/// §5.13 and §5.23 of draft 2, `uniqueItems` and `divisibleBy`, which drafts 0 and 1 do not define.
#[test]
fn unique_items_and_divisible_by() {
    assert_rules(
        &[2],
        &[
            (
                json!({"uniqueItems": true}),
                vec![
                    (json!([1, 2]), true),
                    (json!([1, 1]), false),
                    (json!("aa"), true),
                ],
            ),
            (json!({"uniqueItems": false}), vec![(json!([1, 1]), true)]),
            (
                json!({"divisibleBy": 2}),
                vec![(json!(4), true), (json!(3), false), (json!("a"), true)],
            ),
            (
                json!({"divisibleBy": 0.5}),
                vec![(json!(1.5), true), (json!(1.2), false)],
            ),
        ],
    );
    assert_rules(
        &[0, 1],
        &[
            (json!({"uniqueItems": true}), vec![(json!([1, 1]), true)]),
            (json!({"divisibleBy": 2}), vec![(json!(3), true)]),
        ],
    );
}

/// §5.23 `disallow`: the types no value may have.
#[test]
fn disallow() {
    assert_rules(
        &DRAFTS,
        &[
            (
                json!({"disallow": "string"}),
                vec![(json!(1), true), (json!("a"), false)],
            ),
            (
                json!({"disallow": ["string", "null"]}),
                vec![(json!(1), true), (json!("a"), false), (json!(null), false)],
            ),
            (json!({"disallow": "any"}), vec![(json!(1), false)]),
            (json!({"disallow": []}), vec![(json!(1), true)]),
            // No value is of a type nobody knows.
            (json!({"disallow": "custom"}), vec![(json!(1), true)]),
            (
                json!({"disallow": ["custom", "string"]}),
                vec![(json!(1), true), (json!("a"), false)],
            ),
        ],
    );
}

/// §5.24 `extends`: the value must be valid by each schema extended too.
#[test]
fn extends() {
    assert_rules(
        &DRAFTS,
        &[
            (
                json!({"extends": {"type": "number"}, "minimum": 2}),
                vec![(json!(2), true), (json!(1), false), (json!("a"), false)],
            ),
            (
                json!({"extends": [{"minimum": 2}, {"maximum": 3}]}),
                vec![
                    (json!(2), true),
                    (json!(1), false),
                    (json!(4), false),
                    (json!("a"), true),
                ],
            ),
            (json!({"extends": []}), vec![(json!(1), true)]),
        ],
    );
}

/// Keywords of later drafts are not defined, so they say nothing.
#[test]
fn keywords_of_later_drafts_are_ignored() {
    assert_rules(
        &DRAFTS,
        &[
            (
                json!({
                    "additionalItems": false,
                    "allOf": [{"type": "string"}],
                    "anyOf": [{"type": "string"}],
                    "const": 5,
                    "dependencies": {"a": "b"},
                    "exclusiveMaximum": true,
                    "exclusiveMinimum": true,
                    "items": [{}],
                    "maxProperties": 0,
                    "maximum": 3,
                    "minProperties": 5,
                    "minimum": 3,
                    "multipleOf": 7,
                    "not": {},
                    "oneOf": [],
                    "patternProperties": {"a": {"type": "string"}},
                    "required": ["z"],
                }),
                vec![
                    (json!(3), true),
                    (json!({"a": 1}), true),
                    (json!([1, 2]), true),
                    (json!(2), false),
                ],
            ),
            (
                json!({"properties": {"a": {"optional": true, "required": true}}}),
                vec![(json!({}), true)],
            ),
        ],
    );
}

/// §6.2.1 (drafts 0 and 1, dots) and §6.2.2 (draft 2, slashes): the names of a fragment follow one
/// another with no leading delimiter, one in a name is percent-encoded, and `#` is the root.
#[test]
fn a_ref_follows_its_drafts_fragments() {
    for (draft, delimiter) in DELIMITERS {
        let encoded: &str = if delimiter == '.' { "%2E" } else { "%2F" };
        let to = |segments: &[&str]| -> Value {
            json!({"$ref": format!("#{}", segments.join(&delimiter.to_string()))})
        };
        let name: String = format!("x{delimiter}y z");
        let held: Value = json!({"type": "string"});
        let cases: [(Value, Value); 5] = [
            (
                to(&["definitions", "a"]),
                json!({"definitions": {"a": held}}),
            ),
            (to(&["items", "1"]), json!({"items": [{}, held]})),
            (
                to(&["definitions", &format!("x{encoded}y%20z")]),
                json!({"definitions": {name: held}}),
            ),
            (
                to(&["properties", "q", "extends", "0"]),
                json!({"properties": {"q": {"extends": [held], "optional": true}}}),
            ),
            (
                to(&["properties", "q", "type", "0"]),
                json!({"properties": {"q": {"type": [held], "optional": true}}}),
            ),
        ];
        let rules: Vec<Rule> = cases
            .into_iter()
            .map(|(reference, mut document): (Value, Value)| {
                document["properties"]["p"] = reference;
                (
                    document,
                    vec![(json!({"p": "a"}), true), (json!({"p": 1}), false)],
                )
            })
            .collect();
        assert_rules(&[draft], &rules);
        assert_rules(
            &[draft],
            &[(
                json!({"properties": {"p": {"extends": {"$ref": "#"}, "optional": true}}}),
                vec![(json!({"p": {"p": {}}}), true), (json!({}), true)],
            )],
        );
    }
}

#[test]
fn a_json_pointer_is_not_a_fragment_of_these_drafts() {
    let expected: Vec<Option<String>> = ["#definitions.a", "#definitions.a", "#definitions/a"]
        .map(|spelling: &str| Some(spelling.to_string()))
        .to_vec();
    let actual: Vec<Option<String>> = DRAFTS
        .map(|draft: u8| {
            let schema: Schema = parsed(&in_draft(
                draft,
                json!({"extends": {"$ref": "#/definitions/a"}, "definitions": {"a": {}}}),
            ));
            let error: String = match Registry::new(&schema) {
                Ok(registry) => CompiledSchema::new(&registry)
                    .err()
                    .map_or_else(String::new, |error| error.to_string()),
                Err(error) => error.to_string(),
            };
            error
                .split(['`', '"', ' ', ',', '?', ')', '('])
                .find(|word: &&str| word.starts_with("#definitions"))
                .map(str::to_string)
        })
        .to_vec();
    assert_eq!(expected, actual);
}

/// The draft of a document that did not load is not known, so nor is the right spelling.
#[test]
fn a_ref_to_a_document_that_did_not_load_suggests_no_fragment() {
    let references: [&str; 4] = [
        "http://x/y#/definitions/q~1r",
        "http://x/y#definitions.q",
        "http://x/y#/definitions/q",
        "http://x/y#definitions//q",
    ];
    let expected: Vec<Vec<bool>> = vec![vec![false; references.len()]; 5];
    let actual: Vec<Vec<bool>> = [0, 1, 2, 3, 4]
        .iter()
        .map(|draft: &u8| {
            references
                .iter()
                .map(|reference: &&str| {
                    let schema: Schema = parsed(&in_draft(
                        *draft,
                        json!({"extends": {"$ref": reference}, "not": {"$ref": reference}}),
                    ));
                    Registry::new(&schema)
                        .expect_err("nothing loads it")
                        .to_string()
                        .contains("did you mean")
                })
                .collect()
        })
        .collect();
    assert_eq!(expected, actual);
}

/// An error's absolute location is a JSON Pointer, whatever joins the names of a `$ref`.
#[test]
fn the_absolute_location_of_an_error_is_a_json_pointer() {
    let expected: Vec<Option<String>> =
        vec![Some("https://example.com/s#/definitions/a/type".to_string()); DELIMITERS.len()];
    let actual: Vec<Option<String>> = DELIMITERS
        .iter()
        .map(|(draft, delimiter): &(u8, char)| {
            let schema: Schema = parsed(&in_draft(
                *draft,
                json!({
                    "id": "https://example.com/s",
                    "extends": {"$ref": format!("#definitions{delimiter}a")},
                    "definitions": {"a": {"type": "string"}},
                }),
            ));
            let registry: Registry<'_> = Registry::new(&schema).expect("registers");
            let compiled: CompiledSchema = CompiledSchema::new(&registry).expect("compiles");
            compiled
                .validate(&json!(1))
                .expect_err("not a string")
                .first()
                .and_then(|error| error.absolute_keyword_location().map(str::to_string))
        })
        .collect();
    assert_eq!(expected, actual);
}

/// `definitions` no `$ref` reaches are unknown to the draft, so the validator does not read them;
/// codegen, which writes a type for each, does.
#[cfg(feature = "codegen")]
#[test]
fn only_codegen_checks_an_unreached_definition() {
    let expected: Vec<(bool, bool)> = vec![(true, false); DRAFTS.len()];
    let actual: Vec<(bool, bool)> = DRAFTS
        .iter()
        .map(|draft: &u8| {
            let schema: Schema = parsed(&in_draft(
                *draft,
                json!({
                    "type": "object",
                    "properties": {"p": {"type": "string"}},
                    "definitions": {"unused": {"minItems": -1}},
                }),
            ));
            let registry: Registry<'_> = Registry::new(&schema).expect("registers");
            (
                CompiledSchema::new(&registry).is_ok(),
                json_schema_rs::generate_rust(
                    &[schema.clone()][..],
                    &json_schema_rs::CodeGenSettings::default(),
                )
                .is_ok(),
            )
        })
        .collect();
    assert_eq!(expected, actual);
}

/// An error names `requires`, `minimumCanEqual`, `maximumCanEqual` and `maxDecimal` as the schema
/// does; a missing property is an error of `required`, as `optional` is not there to be named.
#[test]
fn errors_name_the_keywords_written() {
    let located = |draft: u8, schema: Value, instance: Value| -> Vec<String> {
        errors(&in_draft(draft, schema), &instance)
            .into_iter()
            .map(|(location, _)| location)
            .collect()
    };
    let expected: Vec<Vec<&str>> = vec![
        vec!["/required"],
        vec!["/properties/a/requires"],
        vec!["/properties/a/requires/properties/b/type"],
        vec!["/properties/a/$ref/requires"],
        vec!["/properties/a/allOf/1/$ref/requires/properties/b/type"],
        vec!["/minimumCanEqual"],
        vec!["/maximumCanEqual"],
        vec!["/maxDecimal"],
        vec!["/additionalProperties"],
    ];
    let actual: Vec<Vec<String>> = vec![
        located(1, json!({"properties": {"a": {}}}), json!({})),
        located(
            1,
            json!({"properties": {"a": {"requires": "b"}}}),
            json!({"a": 1}),
        ),
        located(
            1,
            json!({"properties": {"a": {"requires": {"properties": {"b": {"type": "string"}}}}}}),
            json!({"a": 1, "b": 1}),
        ),
        located(
            1,
            json!({
                "properties": {"a": {"$ref": "#definitions.x"}},
                "definitions": {"x": {"requires": "b"}},
            }),
            json!({"a": 1}),
        ),
        located(
            1,
            json!({
                "properties": {"a": {"extends": [{}, {"$ref": "#definitions.x"}]}},
                "definitions": {
                    "x": {"requires": {"properties": {"b": {"type": "string"}}}},
                },
            }),
            json!({"a": 1, "b": 1}),
        ),
        located(2, json!({"minimum": 1, "minimumCanEqual": false}), json!(1)),
        located(2, json!({"maximum": 1, "maximumCanEqual": false}), json!(1)),
        located(1, json!({"maxDecimal": 1}), json!(1.25)),
        located(
            1,
            json!({"items": [{}], "additionalProperties": false}),
            json!([1, 2]),
        ),
    ];
    assert_eq!(expected, actual);
}

/// An embedded resource, and a document a `$ref` loads, follow their own draft.
#[test]
fn mixed_drafts() {
    for (draft, _) in DELIMITERS {
        let own: String = uri(draft);
        let accepts = |schema: Value| -> [bool; 2] {
            let schema: Schema = parsed(&schema);
            [json!({"a": {}}), json!({"a": {"b": 1}})]
                .map(|instance: Value| validate(&schema, &instance).is_ok())
        };
        // `b` is required in drafts 0 to 2 and optional in the others.
        let inner = |schema_uri: &str, id: &str| -> Value {
            json!({"$schema": schema_uri, id: "http://example.com/a", "properties": {"b": {}}})
        };
        let expected: Vec<[bool; 2]> = vec![[false, true], [false, true], [true; 2], [true; 2]];
        let actual: Vec<[bool; 2]> = vec![
            accepts(json!({"$schema": DRAFT4, "properties": {"a": inner(&own, "id")}})),
            accepts(json!({"$schema": DRAFT3, "properties": {"a": inner(&own, "id")}})),
            accepts(json!({"$schema": own, "properties": {"a": inner(DRAFT4, "id")}})),
            accepts(json!({"$schema": own, "properties": {"a": inner(DRAFT3, "id")}})),
        ];
        assert_eq!(expected, actual, "draft {draft}");

        let root: Schema = parsed(&json!({
            "$schema": DRAFT4,
            "properties": {"a": {"$ref": "http://example.com/a"}},
        }));
        let registry: Registry<'_> = Registry::builder()
            .document("http://example.com/a", inner(&own, "id"))
            .build(&root)
            .expect("registry");
        let compiled: CompiledSchema = CompiledSchema::new(&registry).expect("it compiles");
        let expected: [bool; 2] = [false, true];
        let actual: [bool; 2] = [json!({"a": {}}), json!({"a": {"b": 1}})]
            .map(|instance: Value| compiled.is_valid(&instance));
        assert_eq!(expected, actual, "draft {draft}");
    }
}

/// A forced draft is read over `$schema`, a default one without it.
#[test]
fn a_draft_set_by_the_settings() {
    for version in [
        SpecVersion::Draft00,
        SpecVersion::Draft01,
        SpecVersion::Draft02,
    ] {
        let forced: JsonSchemaSettings = JsonSchemaSettings::builder()
            .forced_spec_version(version)
            .build();
        let default: JsonSchemaSettings = JsonSchemaSettings::builder()
            .default_spec_version(version)
            .build();
        let named: Value = json!({"$schema": DRAFT4, "properties": {"a": {}}});
        let unnamed: Value = json!({"properties": {"a": {}}});
        let expected: [bool; 4] = [false, false, true, false];
        let actual: [bool; 4] = [
            (&forced, &named),
            (&forced, &unnamed),
            (&default, &named),
            (&default, &unnamed),
        ]
        .map(|(settings, document): (&JsonSchemaSettings, &Value)| {
            let schema: Schema =
                Schema::new_from_serde_value(document, settings).expect("it loads");
            validate(&schema, &json!({})).is_ok()
        });
        assert_eq!(expected, actual, "{version:?}");
    }
}

/// A value its draft does not take is refused where it is written, with what to write.
#[test]
fn a_wrong_value_is_told_what_to_write() {
    let refusals = |draft: u8, schema: Value| -> Vec<String> {
        Schema::new_from_serde_value(&in_draft(draft, schema), &JsonSchemaSettings::default())
            .err()
            .map_or_else(Vec::new, |errors| {
                errors.iter().map(ToString::to_string).collect()
            })
    };
    let schema: Value = json!({"properties": {"a": {
        "type": {"minimum": 1},
        "disallow": [{"type": "string"}],
        "extends": true,
        "optional": "yes",
        "requires": ["b"],
        "maximumCanEqual": false,
        "enum": [],
        "maxDecimal": 0.5,
        "divisibleBy": 0,
    }}});
    let at = |keyword: &str, value: &str, takes: &str| -> String {
        format!("invalid \"{keyword}\" value {value} at /properties/a: expected {takes}")
    };
    let shared = |types: &str, names: &str, values: &str| -> Vec<String> {
        vec![
            at("disallow", r#"[{"type":"string"}]"#, names),
            at("enum", "[]", values),
            at(
                "extends",
                "true",
                "a schema (an object) or an array of schemas (objects)",
            ),
            at("maximumCanEqual", "false", "a boolean beside \"maximum\""),
            at("optional", r#""yes""#, "a boolean"),
            at(
                "requires",
                r#"["b"]"#,
                "a property name or a schema (an object)",
            ),
            at("type", r#"{"minimum":1}"#, types),
        ]
    };
    let mut first: Vec<String> = shared(
        "a type name, or an array of type names and schemas (put a schema in an array)",
        "a type name or an array of type names",
        "an array of at least one value",
    );
    first.push(at(
        "maxDecimal",
        "0.5",
        "a non-negative integer written without a fraction or exponent",
    ));
    let mut second: Vec<String> = shared(
        "a type name, or an array of distinct type names and schemas (put a schema in an array)",
        "a type name or an array of distinct type names",
        "an array of distinct values, at least one",
    );
    second.push(at("divisibleBy", "0", "a number strictly greater than 0"));
    let mut expected: Vec<Vec<String>> = vec![first.clone(), first, second];
    let mut actual: Vec<Vec<String>> = DRAFTS
        .map(|draft: u8| refusals(draft, schema.clone()))
        .to_vec();
    for messages in expected.iter_mut().chain(&mut actual) {
        messages.sort_unstable();
    }
    assert_eq!(expected, actual);
}

/// A schema bundled, dereferenced or put in canonical form is one of the same draft that gives the
/// same verdicts.
#[test]
fn rewritten_documents_load_in_their_draft_and_keep_every_verdict() {
    for (draft, delimiter) in DELIMITERS {
        let to = |name: &str| json!({"$ref": format!("#definitions{delimiter}{name}")});
        let document: Value = in_draft(
            draft,
            json!({
                "properties": {
                    "a": to("optional"),
                    "b": to("required"),
                    "c": {"optional": true, "extends": [to("required")], "requires": "a"},
                    "d": {
                        "optional": true,
                        "type": ["string", {"minimum": 1, "minimumCanEqual": false}],
                        "disallow": ["null"],
                    },
                    "e": {"optional": true, "items": [{}], "additionalProperties": false},
                },
                "definitions": {
                    "optional": {"type": "string", "optional": true},
                    "required": {"type": "number", "maximum": 5, "maximumCanEqual": false},
                },
            }),
        );
        let instances: Vec<Value> = vec![
            json!({}),
            json!({"b": 1}),
            json!({"b": 5}),
            json!({"a": "x", "b": 1}),
            json!({"a": 1, "b": 1}),
            json!({"b": 1, "c": 1}),
            json!({"a": "x", "b": 1, "c": 1}),
            json!({"b": 1, "d": 1}),
            json!({"b": 1, "d": 2}),
            json!({"b": 1, "d": null}),
            json!({"b": 1, "e": [1]}),
            json!({"b": 1, "e": [1, 2]}),
        ];
        let verdicts = |schema: &Schema| -> Vec<bool> {
            instances
                .iter()
                .map(|instance: &Value| validate(schema, instance).is_ok())
                .collect()
        };
        let schema: Schema = parsed(&document);
        let registry: Registry<'_> = Registry::new(&schema).expect("registry");
        let outputs: [Value; 3] = [
            registry.bundle().expect("bundled"),
            registry.dereference().expect("dereferenced"),
            registry.canonicalize().expect("canonical"),
        ];
        let accepted: Vec<bool> = vec![
            false, true, false, true, false, false, true, false, true, false, true, false,
        ];
        let expected: [Vec<bool>; 4] = [(); 4].map(|()| accepted.clone());
        let [bundled, dereferenced, canonical] =
            outputs.map(|output: Value| verdicts(&parsed(&output)));
        let actual: [Vec<bool>; 4] = [verdicts(&schema), bundled, dereferenced, canonical];
        assert_eq!(expected, actual, "draft {draft}");
    }
}
