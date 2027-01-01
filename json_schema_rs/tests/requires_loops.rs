//! A `requires` (drafts 0 to 2) whose schema leads back to it on the same object: it holds while it
//! is being checked, in every way of validating.

use json_schema_rs::{
    CompiledSchema, JsonSchemaSettings, Output, OutputFormat, Registry, Schema, ValidationError,
    ValidationErrorKind,
};
use serde_json::{Map, Value, json};
use std::num::NonZeroUsize;

const DRAFT2: &str = "http://json-schema.org/draft-02/schema#";
const DRAFT4: &str = "http://json-schema.org/draft-04/schema#";
const DRAFT2019: &str = "https://json-schema.org/draft/2019-09/schema";

fn compiled(mut document: Value, annotations: bool) -> CompiledSchema {
    if document.get("$schema").is_none() {
        document["$schema"] = json!(DRAFT2);
    }
    let schema: Schema =
        Schema::new_from_serde_value(&document, &JsonSchemaSettings::default()).expect("it parses");
    let registry: Registry<'_> = Registry::new(&schema).expect("registry");
    CompiledSchema::builder()
        .annotations(annotations)
        .max_errors(NonZeroUsize::new(1000))
        .build(&registry)
        .expect("it compiles")
}

/// The keyword location and message of each error, when every way of validating agrees.
fn errors(document: &Value, instance: &Value) -> Vec<(String, String)> {
    let plain: CompiledSchema = compiled(document.clone(), false);
    let annotating: CompiledSchema = compiled(document.clone(), true);
    let pairs = |errors: Vec<ValidationError>| -> Vec<(String, String)> {
        errors
            .iter()
            .map(|error| (error.keyword_location().to_string(), error.to_string()))
            .collect()
    };
    let found: Vec<(String, String)> = pairs(plain.iter_errors(instance).collect());
    let mut mutated: Value = instance.clone();
    let listed: Vec<Vec<(String, String)>> = vec![
        pairs(plain.validate(instance).err().unwrap_or_default()),
        pairs(annotating.annotations(instance).err().unwrap_or_default()),
        pairs(plain.validate_mut(&mut mutated).err().unwrap_or_default()),
    ];
    assert_eq!(
        vec![found.clone(); listed.len()],
        listed,
        "{document} {instance}"
    );
    let mut verdicts: Vec<bool> = vec![plain.is_valid(instance)];
    for schema in [&plain, &annotating] {
        for format in [
            OutputFormat::Flag,
            OutputFormat::Basic,
            OutputFormat::Detailed,
            OutputFormat::Verbose,
        ] {
            let output: Output = schema.evaluate(instance, format);
            verdicts.push(output.is_valid());
        }
    }
    assert_eq!(
        vec![found.is_empty(); verdicts.len()],
        verdicts,
        "{document} {instance}"
    );
    found
}

fn accepts(document: &Value, instances: &[Value]) -> Vec<bool> {
    instances
        .iter()
        .map(|instance: &Value| errors(document, instance).is_empty())
        .collect()
}

fn definition(name: &str) -> Value {
    json!({"$ref": format!("#definitions/{name}")})
}

/// An optional number that requires the members `names` to match the definitions of their names.
fn number_requiring(names: &[&str]) -> Value {
    json!({"type": "number", "optional": true, "requires": {"properties": defined(names)}})
}

fn defined(names: &[&str]) -> Value {
    names
        .iter()
        .map(|name: &&str| ((*name).to_string(), definition(name)))
        .collect::<Map<String, Value>>()
        .into()
}

fn latitude_and_longitude() -> Value {
    json!({
        "properties": defined(&["lat", "lon"]),
        "definitions": {"lat": number_requiring(&["lon"]), "lon": number_requiring(&["lat"])},
    })
}

#[test]
fn two_members_may_require_each_other() {
    let expected: Vec<bool> = vec![true, false, false, true, true];
    let actual: Vec<bool> = accepts(
        &latitude_and_longitude(),
        &[
            json!({"lat": 1, "lon": 2}),
            json!({"lat": 1, "lon": "x"}),
            json!({"lat": "x", "lon": 1}),
            // Both are optional, so neither has to be there.
            json!({"lat": 1}),
            json!({}),
        ],
    );
    assert_eq!(expected, actual);
}

#[test]
fn an_invalid_member_of_a_loop_is_reported_where_it_was_found() {
    let message: &str = "/lon: expected number, got string";
    let expected: Vec<(String, String)> = [
        "/properties/lon/$ref/type",
        "/properties/lat/$ref/requires/properties/lon/$ref/type",
    ]
    .map(|location: &str| (location.to_string(), message.to_string()))
    .to_vec();
    let actual: Vec<(String, String)> =
        errors(&latitude_and_longitude(), &json!({"lat": 1, "lon": "x"}));
    assert_eq!(expected, actual);
}

/// The root asks only for `a`, which asks for `b`, which asks for `c`, which asks for `a`.
#[test]
fn three_members_may_require_each_other_in_a_loop() {
    let document: Value = json!({
        "properties": defined(&["a"]),
        "definitions": {
            "a": number_requiring(&["b"]),
            "b": number_requiring(&["c"]),
            "c": number_requiring(&["a"]),
        },
    });
    let expected: Vec<bool> = vec![true, false, false, true, true];
    let actual: Vec<bool> = accepts(
        &document,
        &[
            json!({"a": 1, "b": 2, "c": 3}),
            json!({"a": 1, "b": 2, "c": "x"}),
            json!({"a": 1, "b": "x", "c": 3}),
            json!({"a": 1, "c": "x"}),
            json!({"b": "x", "c": "x"}),
        ],
    );
    assert_eq!(expected, actual);
}

#[test]
fn a_requires_may_ask_for_the_schema_that_holds_it() {
    let document: Value = json!({
        "properties": {
            "a": {"type": "number", "optional": true, "requires": {"$ref": "#"}},
            "b": {"type": "number", "optional": true},
        },
    });
    let expected: Vec<bool> = vec![true, false, false, true];
    let actual: Vec<bool> = accepts(
        &document,
        &[
            json!({"a": 1, "b": 2}),
            json!({"a": 1, "b": "x"}),
            json!({"a": "x"}),
            json!({}),
        ],
    );
    assert_eq!(expected, actual);
}

/// The loop goes through what `a` extends, and through references to references.
#[test]
fn a_loop_may_go_through_extends_and_references() {
    let document: Value = json!({
        "properties": defined(&["a"]),
        "definitions": {
            "a": {"optional": true, "extends": definition("base")},
            "base": {"optional": true, "requires": definition("whole")},
            "whole": {"$ref": "#definitions/object"},
            "object": {
                "extends": {"properties": {"c": {"type": "string"}}},
                "properties": {"a": definition("a"), "b": {"type": "number"}},
            },
        },
    });
    let expected: Vec<bool> = vec![true, false, false, false, true];
    let actual: Vec<bool> = accepts(
        &document,
        &[
            json!({"a": 1, "b": 2, "c": "x"}),
            json!({"a": 1, "b": 2, "c": 3}),
            json!({"a": 1, "b": "x", "c": "x"}),
            json!({"a": 1, "b": 2}),
            json!({"b": "x"}),
        ],
    );
    assert_eq!(expected, actual);
}

/// Each object is checked for itself: what holds of the outer one says nothing of the inner one.
#[test]
fn nested_objects_are_checked_each_for_itself() {
    let document: Value = json!({
        "properties": defined(&["size", "inner"]),
        "definitions": {
            "size": {"type": "number", "optional": true, "requires": {"$ref": "#"}},
            "inner": {"optional": true, "requires": {"$ref": "#"}, "extends": {"$ref": "#"}},
        },
    });
    let expected: Vec<bool> = vec![true, false, false, true];
    let actual: Vec<bool> = accepts(
        &document,
        &[
            json!({"size": 1, "inner": {"size": 2, "inner": {"size": 3}}}),
            json!({"size": 1, "inner": {"size": 2, "inner": {"size": "x"}}}),
            json!({"size": "x", "inner": {"size": 2, "inner": {"size": 3}}}),
            json!({"inner": {"inner": {"size": 3}}}),
        ],
    );
    assert_eq!(expected, actual);
}

/// A loop of references alone consumes nothing and goes through no `requires`.
#[test]
fn a_loop_of_references_alone_is_still_an_error() {
    let document: Value = json!({
        "properties": {"a": {"requires": definition("x")}},
        "definitions": {"x": definition("y"), "y": definition("x")},
    });
    let expected: Vec<(String, String)> = vec![(
        "/properties/a/requires/$ref/$ref/$ref".to_string(),
        "root: $ref \"#definitions/x\" loops back to itself without consuming the instance"
            .to_string(),
    )];
    let actual: Vec<(String, String)> = errors(&document, &json!({"a": 1}));
    assert_eq!(expected, actual);
}

/// A schema of draft 4 on the way may fail because the `requires` holds, and neither answer is then
/// right.
#[test]
fn a_loop_through_not_has_no_answer() {
    let document: Value = json!({
        "id": "http://example.com/root",
        "properties": {"a": {"optional": true, "requires": {"$ref": "http://example.com/other"}}},
        "definitions": {"other": {
            "$schema": DRAFT4,
            "id": "http://example.com/other",
            "not": {"$ref": "http://example.com/root"},
        }},
    });
    let expected: Vec<String> = vec![
        "root: requires of property \"a\" loops back to itself through a keyword that fails when it holds"
            .to_string(),
    ];
    let actual: Vec<String> = errors(&document, &json!({"a": 1}))
        .into_iter()
        .map(|(_, message)| message)
        .collect();
    assert_eq!(expected, actual);
}

/// `schema` of draft 2, and what the 2019-09 schema that refers to it did not evaluate refused.
fn closed(mut schema: Value) -> Value {
    schema["$schema"] = json!(DRAFT2);
    schema["$id"] = json!("http://example.com/old");
    schema["id"] = json!("http://example.com/old");
    json!({
        "$schema": DRAFT2019,
        "$id": "http://example.com/new",
        "$ref": "http://example.com/old",
        "unevaluatedProperties": false,
        "$defs": {"old": schema},
    })
}

/// A `requires` is a condition on the object and does not describe it.
#[test]
fn unevaluated_properties_counts_nothing_that_a_requires_evaluates() {
    let looping: Value = closed(json!({
        "properties": defined(&["a", "b"]),
        "definitions": {
            "a": number_requiring(&["b", "c"]),
            "b": number_requiring(&["a"]),
            "c": number_requiring(&["b"]),
        },
    }));
    let straight: Value = closed(json!({
        "properties": {
            "a": {"optional": true, "requires": {"properties": {"c": {"type": "number"}}}},
            "b": {"optional": true},
        },
    }));
    let instances: [Value; 3] = [
        json!({"a": 1, "b": 2}),
        json!({"b": 2}),
        json!({"a": 1, "b": 2, "c": 3}),
    ];
    let expected: [Vec<bool>; 2] = [vec![true, true, false], vec![false, true, false]];
    let actual: [Vec<bool>; 2] =
        [looping, straight].map(|document: Value| accepts(&document, &instances));
    assert_eq!(expected, actual);
}

/// The more holds in the loop, the more is evaluated, so the loop has an answer.
#[test]
fn a_loop_may_go_through_unevaluated_properties() {
    let document: Value = closed(json!({
        "properties": {
            "a": {"optional": true, "requires": {"$ref": "http://example.com/new"}},
            "b": {"type": "number", "optional": true},
        },
    }));
    let expected: Vec<bool> = vec![true, false, false, false];
    let actual: Vec<bool> = accepts(
        &document,
        &[
            json!({"a": 1, "b": 2}),
            json!({"a": 1, "b": "x"}),
            json!({"a": 1, "c": 3}),
            json!({"c": 3}),
        ],
    );
    assert_eq!(expected, actual);
}

/// Members that all require each other are checked in time that grows with their number, not with
/// the ways round, whether or not a keyword asks which members were evaluated.
#[test]
fn members_that_all_require_each_other_are_checked_once_each() {
    let names: Vec<String> = (0..24).map(|index: u32| format!("m{index}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let document: Value = json!({
        "properties": defined(&names),
        "definitions": names
            .iter()
            .map(|name: &&str| ((*name).to_string(), number_requiring(&names)))
            .collect::<Map<String, Value>>(),
    });
    let holding = |last: Value| -> Value {
        let mut members: Map<String, Value> = names
            .iter()
            .map(|name: &&str| ((*name).to_string(), json!(1)))
            .collect();
        members.insert("m23".to_string(), last);
        members.into()
    };
    let instances: [Value; 2] = [holding(json!(1)), holding(json!("x"))];
    let expected: [Vec<bool>; 2] = [vec![true, false], vec![true, false]];
    let actual: [Vec<bool>; 2] =
        [document.clone(), closed(document)].map(|document: Value| accepts(&document, &instances));
    assert_eq!(expected, actual);
}

/// The keyword location and message of each error and, below each union, of its causes.
fn with_causes(errors: &[ValidationError], depth: usize) -> Vec<String> {
    errors
        .iter()
        .flat_map(|error: &ValidationError| {
            let line: String =
                format!("{}{} {error}", "  ".repeat(depth), error.keyword_location());
            let causes: Vec<String> = match error.kind() {
                ValidationErrorKind::NoSubschemaMatched { causes, .. } if causes.is_empty() => {
                    vec!["no cause".to_string()]
                }
                ValidationErrorKind::NoSubschemaMatched { causes, .. } => {
                    with_causes(causes, depth + 1)
                }
                _ => Vec::new(),
            };
            std::iter::once(line).chain(causes)
        })
        .collect()
}

/// The causes of a union are a list of their own, so a failure whose errors another list has gives
/// its reason there too, in one error.
#[test]
fn a_failure_reported_elsewhere_is_one_error_among_the_causes_of_a_union() {
    let member: Value = json!({"a": {"$ref": "#definitions/a"}});
    let document: Value = json!({
        "definitions": {"a": {"requires": {
            "properties": {"a": {"$ref": "#definitions/a"}, "b": {"type": "string"}},
        }}},
        "properties": member,
        "type": [{"properties": member}],
    });
    let found: Vec<ValidationError> = compiled(document, false)
        .validate(&json!({"a": 1, "b": 1}))
        .expect_err("b is no string");
    let expected: Vec<&str> = vec![
        "/properties/a/$ref/requires/properties/b/type /b: expected string, got number",
        "/anyOf root: instance does not match any of the 1 subschema(s)",
        "  /anyOf/0/properties/a/$ref/requires root: object does not match what property \"a\" \
         requires; the errors are given where it was first checked",
    ];
    let actual: Vec<String> = with_causes(&found, 0);
    assert_eq!(expected, actual);
}

#[test]
fn a_union_that_fails_through_a_loop_always_has_a_cause() {
    let draft_1: Value = json!({
        "$schema": "http://json-schema.org/draft-01/schema#",
        "definitions": {
            "d2": {
                "extends": [{"$ref": "#definitions.d3"}],
                "properties": {"d": {"type": "string"}},
            },
            "d3": {
                "extends": {"properties": {"d": {"requires": {"$ref": "#definitions.d3"}}}},
                "type": [{"properties": {
                    "c": {"requires": {"$ref": "#definitions.d2"}},
                    "d": {"requires": {"$ref": "#definitions.d2"}},
                }}],
            },
        },
        "properties": {"d": {"requires": {"$ref": "#definitions.d2"}}},
    });
    let found: Vec<ValidationError> = compiled(draft_1, false)
        .validate(&json!({"c": 1, "d": 1}))
        .expect_err("d is no string");
    let expected: bool = false;
    let actual: bool = with_causes(&found, 0).contains(&"no cause".to_string());
    assert_eq!(expected, actual);
}

/// Each way round leads to every nested object again, so what is traced must not grow with the ways.
#[test]
fn nested_objects_whose_members_all_require_each_other_are_traced_once_per_schema() {
    let names: [&str; 5] = ["a", "b", "c", "d", "e"];
    let asked: Value = json!({"title": "asked", "properties": defined(&names)});
    let document: Value = json!({
        "properties": defined(&names),
        "definitions": names.map(|name: &str| (name.to_string(), json!({
            "title": name,
            "type": "object",
            "optional": true,
            "properties": defined(&names),
            "requires": asked,
        }))).into_iter().collect::<Map<String, Value>>(),
    });
    // Each object holds another in its first member, down to `innermost`.
    let nested = |innermost: Value| -> Value {
        (0..10).fold(innermost, |inner: Value, _| {
            let mut object: Value = names
                .iter()
                .map(|name: &&str| ((*name).to_string(), json!({})))
                .collect::<Map<String, Value>>()
                .into();
            object["a"] = inner;
            object
        })
    };
    let expected: Vec<bool> = vec![true, false];
    let actual: Vec<bool> = accepts(&document, &[nested(json!({})), nested(json!(1))]);
    assert_eq!(expected, actual);
}

/// What a long way round costs of the stack is counted, so it ends in the depth error.
#[test]
fn a_loop_through_many_members_never_overflows_the_stack() {
    let count: usize = 3_000;
    let name = |i: usize| format!("m{}", i % count);
    let definitions: Map<String, Value> = (0..count)
        .map(|i| {
            let (this, next): (String, String) = (name(i), name(i + 1));
            (this, number_requiring(&[&next]))
        })
        .collect();
    let document: Value = json!({
        "properties": {"m0": definition("m0")},
        "definitions": definitions,
    });
    let instance: Value = (0..count)
        .map(|i| (name(i), json!(1)))
        .collect::<Map<String, Value>>()
        .into();
    let expected: Vec<String> = vec!["root: evaluation nested deeper than 512 levels".to_string()];
    let actual: Vec<String> = errors(&document, &instance)
        .into_iter()
        .map(|(_, message)| message)
        .collect();
    assert_eq!(expected, actual);
}

/// The definitions of a made-up schema: what each asks of the object it is used on.
struct Asks {
    /// The members that must be numbers when they are there.
    numbers: Vec<usize>,
    /// The members that, when there, require a definition.
    requires: Vec<(usize, usize)>,
    /// A later definition that must hold.
    extends: Option<usize>,
    /// Two later definitions one of which must hold.
    union: Option<(usize, usize)>,
}

/// The largest set of definitions that hold, each when what it asks for does.
fn holding(definitions: &[Asks], members: &[Option<bool>]) -> Vec<bool> {
    let mut holds: Vec<bool> = vec![true; definitions.len()];
    loop {
        let next: Vec<bool> = definitions
            .iter()
            .map(|asks: &Asks| {
                asks.numbers
                    .iter()
                    .all(|member: &usize| members[*member] != Some(false))
                    && asks
                        .requires
                        .iter()
                        .all(|(member, asked)| members[*member].is_none() || holds[*asked])
                    && asks.extends.is_none_or(|asked: usize| holds[asked])
                    && asks
                        .union
                        .is_none_or(|(left, right)| holds[left] || holds[right])
            })
            .collect();
        if next == holds {
            return holds;
        }
        holds = next;
    }
}

fn document(definitions: &[Asks]) -> Value {
    let named = |index: usize| -> Value { definition(&format!("d{index}")) };
    let schemas: Map<String, Value> = definitions
        .iter()
        .enumerate()
        .map(|(index, asks)| {
            let mut properties: Map<String, Value> = Map::new();
            for member in &asks.numbers {
                properties.insert(
                    format!("m{member}"),
                    json!({"type": "number", "optional": true}),
                );
            }
            for (member, asked) in &asks.requires {
                let property: &mut Value = properties
                    .entry(format!("m{member}"))
                    .or_insert_with(|| json!({"optional": true}));
                property["requires"] = named(*asked);
            }
            let mut schema: Value = json!({"title": format!("d{index}"), "properties": properties});
            if let Some(asked) = asks.extends {
                schema["extends"] = named(asked);
            }
            if let Some((left, right)) = asks.union {
                schema["type"] = if left == right {
                    json!([named(left)])
                } else {
                    json!([named(left), named(right)])
                };
            }
            (format!("d{index}"), schema)
        })
        .collect();
    json!({"extends": named(0), "definitions": schemas})
}

/// Loops that cross, with unions in them whose branches fail after a `requires` in them was assumed
/// to hold: the verdict is that of the largest set of schemas that hold together.
#[test]
fn every_way_of_validating_finds_the_largest_set_that_holds() {
    let mut state: u64 = 1;
    let mut below = |limit: usize| -> usize {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from((state >> 33) % u64::try_from(limit).expect("small")).expect("small")
    };
    let mut expected: Vec<(Value, Value, bool)> = Vec::new();
    let mut actual: Vec<(Value, Value, bool)> = Vec::new();
    for _ in 0..150 {
        let count: usize = 3 + below(4);
        let definitions: Vec<Asks> = (0..count)
            .map(|index: usize| {
                let later =
                    |pick: usize| -> usize { index + 1 + pick % (count - index - 1).max(1) };
                let last: bool = index + 1 == count;
                Asks {
                    numbers: (0..3).filter(|_| below(4) == 0).collect(),
                    requires: (0..3)
                        .filter_map(|member: usize| {
                            let asks: bool = below(2) == 0;
                            if asks {
                                Some((member, below(count)))
                            } else {
                                None
                            }
                        })
                        .collect(),
                    extends: (below(4) == 0 && !last).then(|| later(below(count))),
                    union: (below(2) == 0 && !last)
                        .then(|| (later(below(count)), later(below(count)))),
                }
            })
            .collect();
        let schema: Value = document(&definitions);
        for _ in 0..3 {
            let members: Vec<Option<bool>> = (0..3)
                .map(|_| [None, Some(true), Some(true), Some(false)][below(4)])
                .collect();
            let instance: Value = members
                .iter()
                .enumerate()
                .filter_map(|(member, number)| {
                    let value: Value = if (*number)? { json!(1) } else { json!("x") };
                    Some((format!("m{member}"), value))
                })
                .collect::<Map<String, Value>>()
                .into();
            let valid: bool = errors(&schema, &instance).is_empty();
            expected.push((
                schema.clone(),
                instance.clone(),
                holding(&definitions, &members)[0],
            ));
            actual.push((schema.clone(), instance, valid));
        }
    }
    let wrong: Vec<(&(Value, Value, bool), bool)> = expected
        .iter()
        .zip(&actual)
        .filter(|(expected, actual)| expected != actual)
        .map(|(expected, actual)| (expected, actual.2))
        .take(1)
        .collect();
    assert_eq!(Vec::<(&(Value, Value, bool), bool)>::new(), wrong);
}
