//! `CoerceTypes::Arrays` under recursive array schemas: `validate_mut` returns, and leaves alone a
//! scalar no number of arrays would make valid. Each test runs in a child process (this test
//! binary filtered to one test) under an address-space limit and a timeout, so a value that
//! grows without end fails the child at once instead of exhausting the machine. Linux only: it
//! relies on `ulimit -v` and `timeout`.
#![cfg(target_os = "linux")]

use json_schema_rs::{CoerceTypes, CompiledSchema, JsonSchema, Registry};
use serde_json::{Value, json};
use std::process::{Command, Output};

/// Environment variable naming the test a child process runs for real.
const CHILD_ENV: &str = "JSON_SCHEMA_RS_COERCE_RECURSIVE_ARRAYS_CHILD";
/// Printed by a child process when the test body completed.
const CHILD_PASSED_MARKER: &str = "json-schema-rs coerce-recursive-arrays child passed";
/// The child's address-space limit, in KiB (`ulimit -v`): 512 MiB.
const ADDRESS_SPACE_KIB: u32 = 512 * 1024;
/// How long a child may run, in seconds, before `timeout` kills it.
const TIMEOUT_SECONDS: u32 = 10;

/// Runs `body` in a child process limited to [`ADDRESS_SPACE_KIB`] and [`TIMEOUT_SECONDS`]; the
/// test passes when the body completes there.
fn in_limited_child(test_name: &str, body: impl FnOnce()) {
    if std::env::var(CHILD_ENV).is_ok_and(|name| name == test_name) {
        body();
        println!("{CHILD_PASSED_MARKER}");
        return;
    }
    let exe = std::env::current_exe().expect("path of the running test binary");
    let output: Output = Command::new("timeout")
        .arg(TIMEOUT_SECONDS.to_string())
        .args([
            "sh",
            "-c",
            &format!("ulimit -v {ADDRESS_SPACE_KIB} && exec \"$0\" \"$@\""),
        ])
        .arg(exe)
        .args([test_name, "--exact", "--nocapture", "--test-threads=1"])
        .env(CHILD_ENV, test_name)
        .output()
        .expect("run child test process");
    let stdout: String = String::from_utf8_lossy(&output.stdout).into_owned();
    let expected: (bool, bool) = (true, true);
    let actual: (bool, bool) = (
        output.status.success(),
        stdout.contains(CHILD_PASSED_MARKER),
    );
    assert_eq!(
        expected,
        actual,
        "child {test_name} ({}):\n{stdout}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The verdict of `validate_mut` with `CoerceTypes::Arrays` (and defaults applied) for
/// `instance` against `schema`, and the instance as it was left.
fn coerce_arrays(schema: &Value, mut instance: Value) -> (bool, Value) {
    let schema: JsonSchema = serde_json::from_value(schema.clone()).expect("parse schema");
    let registry: Registry<'_> = Registry::new(&schema).expect("build registry");
    let compiled: CompiledSchema = CompiledSchema::builder()
        .coerce_types(Some(CoerceTypes::Arrays))
        .apply_defaults(true)
        .build(&registry)
        .expect("compile schema");
    let verdict: bool = compiled.validate_mut(&mut instance).is_ok();
    (verdict, instance)
}

/// An array whose items are arrays of the same schema.
fn self_reference() -> Value {
    json!({"$ref": "#/$defs/d1", "$defs": {"d1": {"type": "array", "items": {"$ref": "#/$defs/d1"}}}})
}

#[test]
fn scalar_under_an_array_of_itself_is_left_alone() {
    in_limited_child("scalar_under_an_array_of_itself_is_left_alone", || {
        for scalar in [json!(1), json!("a"), json!(""), json!(null), json!(true)] {
            let expected: (bool, Value) = (false, scalar.clone());
            let actual: (bool, Value) = coerce_arrays(&self_reference(), scalar);
            assert_eq!(expected, actual);
        }
    });
}

#[test]
fn scalar_items_under_an_array_of_itself_are_left_alone() {
    in_limited_child(
        "scalar_items_under_an_array_of_itself_are_left_alone",
        || {
            for instance in [json!([1]), json!([[1]]), json!([[], "a", [2, []]])] {
                let expected: (bool, Value) = (false, instance.clone());
                let actual: (bool, Value) = coerce_arrays(&self_reference(), instance);
                assert_eq!(expected, actual);
            }
        },
    );
}

#[test]
fn scalar_under_arrays_of_each_other_is_left_alone() {
    in_limited_child("scalar_under_arrays_of_each_other_is_left_alone", || {
        let schema: Value = json!({
            "$ref": "#/$defs/a",
            "$defs": {
                "a": {"type": "array", "items": {"$ref": "#/$defs/b"}},
                "b": {"type": "array", "items": {"$ref": "#/$defs/a"}},
            },
        });
        let expected: (bool, Value) = (false, json!(1));
        let actual: (bool, Value) = coerce_arrays(&schema, json!(1));
        assert_eq!(expected, actual);
    });
}

/// The levels above the cycle are not wrapped either: they cannot make the scalar valid.
#[test]
fn scalar_above_a_recursive_array_is_left_alone() {
    in_limited_child("scalar_above_a_recursive_array_is_left_alone", || {
        let schema: Value = json!({
            "type": "array",
            "items": {"type": "array", "items": {"$ref": "#/$defs/d1"}},
            "$defs": {"d1": {"type": "array", "items": {"$ref": "#/$defs/d1"}}},
        });
        let expected: (bool, Value) = (false, json!(1));
        let actual: (bool, Value) = coerce_arrays(&schema, json!(1));
        assert_eq!(expected, actual);
    });
}

#[test]
fn scalar_under_a_cycle_through_all_of_is_left_alone() {
    in_limited_child("scalar_under_a_cycle_through_all_of_is_left_alone", || {
        let schema: Value = json!({
            "allOf": [{"type": "array"}, {"items": {"allOf": [{"$ref": "#"}]}}],
        });
        let expected: (bool, Value) = (false, json!(1));
        let actual: (bool, Value) = coerce_arrays(&schema, json!(1));
        assert_eq!(expected, actual);
    });
}

#[test]
fn scalar_under_a_cycle_through_tuple_items_is_left_alone() {
    in_limited_child(
        "scalar_under_a_cycle_through_tuple_items_is_left_alone",
        || {
            for schema in [
                json!({"type": "array", "prefixItems": [{"$ref": "#"}]}),
                json!({
                    "$schema": "http://json-schema.org/draft-07/schema#",
                    "type": "array",
                    "items": [{"$ref": "#"}],
                }),
            ] {
                let expected: (bool, Value) = (false, json!(1));
                let actual: (bool, Value) = coerce_arrays(&schema, json!(1));
                assert_eq!(expected, actual, "{schema}");
            }
        },
    );
}

/// A dynamic reference changes nothing, so only the array around it is added, however it recurs.
#[test]
fn scalar_under_a_cycle_through_a_dynamic_reference_is_wrapped_once() {
    in_limited_child(
        "scalar_under_a_cycle_through_a_dynamic_reference_is_wrapped_once",
        || {
            for schema in [
                json!({"$dynamicAnchor": "node", "type": "array", "items": {"$dynamicRef": "#node"}}),
                json!({
                    "$schema": "https://json-schema.org/draft/2019-09/schema",
                    "$recursiveAnchor": true,
                    "type": "array",
                    "items": {"$recursiveRef": "#"},
                }),
            ] {
                let expected: (bool, Value) = (false, json!([1]));
                let actual: (bool, Value) = coerce_arrays(&schema, json!(1));
                assert_eq!(expected, actual, "{schema}");
            }
        },
    );
}

/// Without a dynamic anchor both are ordinary references.
#[test]
fn scalar_under_a_cycle_through_a_static_dynamic_reference_is_left_alone() {
    in_limited_child(
        "scalar_under_a_cycle_through_a_static_dynamic_reference_is_left_alone",
        || {
            for schema in [
                json!({"$anchor": "node", "type": "array", "items": {"$dynamicRef": "#node"}}),
                json!({
                    "$schema": "https://json-schema.org/draft/2019-09/schema",
                    "type": "array",
                    "items": {"$recursiveRef": "#"},
                }),
            ] {
                let expected: (bool, Value) = (false, json!(1));
                let actual: (bool, Value) = coerce_arrays(&schema, json!(1));
                assert_eq!(expected, actual, "{schema}");
            }
        },
    );
}

/// Twelve cycles of prime lengths that apply together: their schemas coincide again only after
/// 7,420,738,134,810 arrays.
fn cycles_of_many_lengths() -> Value {
    let mut defs: serde_json::Map<String, Value> = serde_json::Map::new();
    let mut starts: Vec<Value> = Vec::new();
    for length in [2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37] {
        starts.push(json!({"$ref": format!("#/$defs/c{length}_0")}));
        for step in 0..length {
            let next: usize = (step + 1) % length;
            defs.insert(
                format!("c{length}_{step}"),
                json!({"type": "array", "items": {"$ref": format!("#/$defs/c{length}_{next}")}}),
            );
        }
    }
    json!({"allOf": starts, "$defs": defs})
}

#[test]
fn scalar_under_cycles_of_many_lengths_is_left_alone() {
    in_limited_child("scalar_under_cycles_of_many_lengths_is_left_alone", || {
        let expected: (bool, Value) = (false, json!(1));
        let actual: (bool, Value) = coerce_arrays(&cycles_of_many_lengths(), json!(1));
        assert_eq!(expected, actual);
    });
}

/// The arrays below one scalar are followed once for all of them: once for each would take
/// minutes.
#[test]
fn many_scalars_under_cycles_of_many_lengths_are_left_alone() {
    in_limited_child(
        "many_scalars_under_cycles_of_many_lengths_are_left_alone",
        || {
            let instance: Value = (0..20_000).collect();
            let expected: (bool, Value) = (false, instance.clone());
            let actual: (bool, Value) = coerce_arrays(&cycles_of_many_lengths(), instance);
            assert_eq!(expected, actual);
        },
    );
}

/// The same schema wraps one scalar and not another, whichever comes first.
#[test]
fn scalars_a_level_of_a_cycle_takes_are_wrapped_among_scalars_it_does_not_take() {
    in_limited_child(
        "scalars_a_level_of_a_cycle_takes_are_wrapped_among_scalars_it_does_not_take",
        || {
            let schema = |draft: &str, level: Value| -> Value {
                json!({
                    "$schema": draft,
                    "items": {"$ref": "#/definitions/a"},
                    "definitions": {
                        "a": {"type": "array", "items": {"$ref": "#/definitions/b"}},
                        "b": {"type": level, "items": {"$ref": "#/definitions/a"}},
                    },
                })
            };
            let draft4: &str = "http://json-schema.org/draft-04/schema#";
            let draft7: &str = "http://json-schema.org/draft-07/schema#";
            let scalars: Value = json!(["a", 1.5, "1.0", 1.0, "", "5", 5, true, null, "true", "a"]);
            for (schema, left) in [
                (
                    schema(draft7, json!(["array", "integer"])),
                    json!(["a", 1.5, [1.0], [1.0], "", [5], [5], [1], [0], "true", "a"]),
                ),
                (
                    schema(draft4, json!(["array", "integer"])),
                    json!(["a", 1.5, "1.0", 1.0, "", [5], [5], [1], [0], "true", "a"]),
                ),
                (
                    schema(draft7, json!(["array", "number"])),
                    json!([
                        "a",
                        [1.5],
                        [1.0],
                        [1.0],
                        "",
                        [5],
                        [5],
                        [1],
                        [0],
                        "true",
                        "a"
                    ]),
                ),
                (
                    schema(draft7, json!(["array", "boolean"])),
                    json!([
                        "a",
                        1.5,
                        "1.0",
                        [true],
                        "",
                        "5",
                        5,
                        [true],
                        [false],
                        [true],
                        "a"
                    ]),
                ),
                (
                    schema(draft7, json!(["array", "null"])),
                    json!([
                        "a",
                        1.5,
                        "1.0",
                        1.0,
                        [null],
                        "5",
                        5,
                        true,
                        [null],
                        "true",
                        "a"
                    ]),
                ),
            ] {
                let reversed = |value: &Value| -> Value {
                    value
                        .as_array()
                        .expect("array")
                        .iter()
                        .rev()
                        .cloned()
                        .collect()
                };
                let expected: [(bool, Value); 2] = [(false, reversed(&left)), (false, left)];
                let actual: [(bool, Value); 2] = [
                    coerce_arrays(&schema, reversed(&scalars)),
                    coerce_arrays(&schema, scalars.clone()),
                ];
                assert_eq!(expected, actual, "{schema}");
            }
        },
    );
}

/// A recursive schema that also accepts or converts the scalar needs no array.
#[test]
fn scalar_a_recursive_array_schema_accepts_is_converted_in_place() {
    in_limited_child(
        "scalar_a_recursive_array_schema_accepts_is_converted_in_place",
        || {
            let schema: Value = json!({"type": ["array", "integer"], "items": {"$ref": "#"}});
            let expected: (bool, Value) = (true, json!([1, [2, 3]]));
            let actual: (bool, Value) = coerce_arrays(&schema, json!(["1", ["2", 3]]));
            assert_eq!(expected, actual);
        },
    );
}

/// A recursive cycle with a level that takes the scalar is wrapped down to that level.
#[test]
fn scalar_is_wrapped_down_to_the_level_of_a_cycle_that_takes_it() {
    in_limited_child(
        "scalar_is_wrapped_down_to_the_level_of_a_cycle_that_takes_it",
        || {
            let schema: Value = json!({
                "type": "array",
                "items": {"type": "array", "items": {"type": ["array", "integer"], "items": {"$ref": "#"}}},
            });
            let expected: (bool, Value) = (true, json!([[1]]));
            let actual: (bool, Value) = coerce_arrays(&schema, json!("1"));
            assert_eq!(expected, actual);
        },
    );
}

/// A default is inserted as written, so one that lacks its own property does not grow.
#[test]
fn default_on_a_recursive_schema_is_inserted_once() {
    in_limited_child("default_on_a_recursive_schema_is_inserted_once", || {
        let schema: Value = json!({
            "type": "object",
            "properties": {
                "child": {"$ref": "#", "default": {}},
                "list": {"type": "array", "items": {"$ref": "#"}, "default": [{}]},
            },
        });
        let expected: (bool, Value) = (true, json!({"child": {}, "list": [{}]}));
        let actual: (bool, Value) = coerce_arrays(&schema, json!({}));
        assert_eq!(expected, actual);
    });
}
