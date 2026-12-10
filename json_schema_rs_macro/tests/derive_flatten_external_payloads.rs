//! Integration test: the payloads of an externally tagged enum read from serde's buffered copy
//! (under `#[serde(flatten)]`, or as an internally tagged newtype's payload). There a unit (a
//! unit variant, a `()` payload) reads an empty map as well as `null`, and a struct variant
//! without flattened fields reads the sequence of its fields in order as well as a map. The
//! agreement tests run the same instances through serde (from their text, in every order of
//! their keys) and through the derived schema, on every target the validator reads, for the
//! 2020-12 model (`schema()`) and the target document (`to_value()`) alike.

use json_schema_rs::{
    GeneratedSchema, ReverseCodeGenSettings, Schema, SchemaGenerator, TargetDialect, ToJsonSchema,
};
use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Every target whose documents the validator reads.
const EVERY_TARGET: [TargetDialect; 6] = [
    TargetDialect::Draft04,
    TargetDialect::Draft06,
    TargetDialect::Draft07,
    TargetDialect::Draft201909,
    TargetDialect::Draft202012,
    TargetDialect::OpenApi31,
];

/// The targets with `unevaluatedProperties`, which a `deny_unknown_fields` parent flattening an
/// externally tagged enum needs (the older drafts report it as unrepresentable).
const UNEVALUATED_TARGETS: [TargetDialect; 3] = [
    TargetDialect::Draft201909,
    TargetDialect::Draft202012,
    TargetDialect::OpenApi31,
];

/// The document `T` generates for `target`.
fn generated<T: ToJsonSchema>(target: TargetDialect) -> GeneratedSchema {
    SchemaGenerator::new(ReverseCodeGenSettings {
        dialect: Some(target),
        ..ReverseCodeGenSettings::default()
    })
    .into_root_schema_for::<T>()
    .expect("schema")
}

/// Every order of `instance`'s keys, as JSON text (its values as `serde_json` writes them).
fn every_key_order(instance: &Value) -> Vec<String> {
    let entries: Vec<(&String, &Value)> = instance.as_object().expect("object").iter().collect();
    let mut order: Vec<usize> = (0..entries.len()).collect();
    let mut texts: Vec<String> = Vec::new();
    loop {
        let members: Vec<String> = order
            .iter()
            .map(|&index: &usize| {
                let (key, value): (&String, &Value) = entries[index];
                format!("{}:{value}", Value::String(key.clone()))
            })
            .collect();
        texts.push(format!("{{{}}}", members.join(",")));
        // The next permutation in lexicographic order, until the last.
        let Some(pivot) = (1..order.len())
            .rev()
            .find(|&at: &usize| order[at - 1] < order[at])
        else {
            return texts;
        };
        let swap: usize = (pivot..order.len())
            .rev()
            .find(|&at: &usize| order[at] > order[pivot - 1])
            .expect("a larger index after the pivot");
        order.swap(pivot - 1, swap);
        order[pivot..].reverse();
    }
}

/// For each of `targets`, the verdicts serde gives `T` from the text of each instance in every
/// order of its keys, once for the model and once for the document.
fn serde_verdicts<T: for<'de> Deserialize<'de>>(
    targets: &[TargetDialect],
    instances: &[Value],
) -> Vec<[Vec<BTreeSet<bool>>; 2]> {
    let verdicts: Vec<BTreeSet<bool>> = instances
        .iter()
        .map(|instance: &Value| {
            every_key_order(instance)
                .iter()
                .map(|text: &String| serde_json::from_str::<T>(text).is_ok())
                .collect()
        })
        .collect();
    vec![[verdicts.clone(), verdicts]; targets.len()]
}

/// For each of `targets`, whether the model and then the document of `T` accept each instance,
/// each verdict alone in a set, to compare with [`serde_verdicts`].
fn schema_verdicts<T: ToJsonSchema>(
    targets: &[TargetDialect],
    instances: &[Value],
) -> Vec<[Vec<BTreeSet<bool>>; 2]> {
    targets
        .iter()
        .map(|&target: &TargetDialect| {
            let generated: GeneratedSchema = generated::<T>(target);
            let model: Schema = Schema::from(generated.schema().clone());
            let text: String = generated.to_value().to_string();
            let document: Schema = Schema::try_from(text.as_str()).expect("parse");
            [&model, &document].map(|schema: &Schema| {
                instances
                    .iter()
                    .map(|instance: &Value| {
                        BTreeSet::from([json_schema_rs::validate(schema, instance).is_ok()])
                    })
                    .collect()
            })
        })
        .collect()
}

/// An externally tagged enum with every shape of variant serde reads differently from a
/// buffered copy, and some it reads the same.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum Payloads {
    A(u8),
    #[serde(alias = "c")]
    C,
    U(()),
    D {
        x: u8,
    },
    O {
        x: u8,
        y: Option<u8>,
    },
    F {
        #[serde(default)]
        x: u8,
        y: u8,
        #[serde(default)]
        z: u8,
    },
    G {},
    S {
        #[serde(skip)]
        s: u8,
        x: u8,
    },
    M {
        x: u8,
        #[serde(flatten)]
        m: BTreeMap<String, u8>,
    },
    T(u8, u8),
}

/// A parent flattening [`Payloads`] beside its own `p`.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningPayloads {
    p: u8,
    #[serde(flatten)]
    payloads: Payloads,
}

/// [`FlatteningPayloads`], `deny_unknown_fields`.
#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DenyingFlatteningPayloads {
    p: u8,
    #[serde(flatten)]
    payloads: Payloads,
}

/// A parent flattening an `Option` of [`Payloads`] beside its own `p`.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningOptionalPayloads {
    p: u8,
    #[serde(flatten)]
    payloads: Option<Payloads>,
}

/// An internally tagged enum whose newtype variant holds [`Payloads`]: serde reads the payload
/// from a buffered copy of the object less the tag.
#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum HoldingPayloads {
    V(Payloads),
}

/// An externally tagged enum of unit variants only (a value enum as a value).
#[derive(Deserialize, ToJsonSchema)]
enum Units {
    X,
    Y,
}

/// A parent flattening [`Units`] beside its own `p`.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningUnits {
    p: u8,
    #[serde(flatten)]
    units: Units,
}

/// The payloads of one variant key each, holding `p`.
fn payload_instances() -> Vec<Value> {
    [
        json!({"A": 1}),
        json!({"A": {}}),
        json!({"C": null}),
        json!({"C": {}}),
        json!({"c": {}}),
        json!({"C": {"a": 1}}),
        json!({"C": []}),
        json!({"C": 0}),
        json!({"U": null}),
        json!({"U": {}}),
        json!({"U": {"a": 1}}),
        json!({"U": []}),
        json!({"D": {"x": 1}}),
        json!({"D": [1]}),
        json!({"D": ["s"]}),
        json!({"D": [1, 2]}),
        json!({"D": []}),
        json!({"D": null}),
        json!({"O": {"x": 1, "y": 2}}),
        json!({"O": [1, null]}),
        json!({"O": [1, 2]}),
        json!({"O": [1]}),
        json!({"O": [1, "s"]}),
        json!({"F": []}),
        json!({"F": [1]}),
        json!({"F": [1, 2]}),
        json!({"F": [1, 2, 3]}),
        json!({"F": [1, 2, 3, 4]}),
        json!({"G": {}}),
        json!({"G": []}),
        json!({"G": [1]}),
        json!({"G": null}),
        json!({"S": [1]}),
        json!({"S": [1, 2]}),
        json!({"M": {"x": 1}}),
        json!({"M": [1]}),
        json!({"T": [1, 2]}),
        json!({"T": {"0": 1, "1": 2}}),
    ]
    .into_iter()
    .map(|mut instance: Value| {
        instance["p"] = json!(1);
        instance
    })
    .collect()
}

/// Objects holding `p` and two variant keys on which serde gives the same verdict in every key
/// order (a parent that ignores unknown keys reads the first and ignores the other).
fn two_key_instances() -> Vec<Value> {
    vec![
        json!({"p": 1, "C": {}, "A": 1}),
        json!({"p": 1, "U": {}, "D": [1]}),
        json!({"p": 1, "C": null, "U": {}}),
        json!({"p": 1, "G": [], "F": [0, 1]}),
        json!({"p": 1, "C": [], "D": [1, 2]}),
    ]
}

#[test]
fn a_flattened_externally_tagged_enum_agrees_with_serde_on_buffered_payloads() {
    let instances: Vec<Value> = payload_instances()
        .into_iter()
        .chain(two_key_instances())
        .collect();
    let expected: Vec<[Vec<BTreeSet<bool>>; 2]> =
        serde_verdicts::<FlatteningPayloads>(&EVERY_TARGET, &instances);
    let actual: Vec<[Vec<BTreeSet<bool>>; 2]> =
        schema_verdicts::<FlatteningPayloads>(&EVERY_TARGET, &instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_deny_unknown_fields_parent_flattening_an_externally_tagged_enum_agrees_with_serde_on_buffered_payloads()
 {
    let instances: Vec<Value> = payload_instances()
        .into_iter()
        .chain(two_key_instances())
        .collect();
    let expected: Vec<[Vec<BTreeSet<bool>>; 2]> =
        serde_verdicts::<DenyingFlatteningPayloads>(&UNEVALUATED_TARGETS, &instances);
    let actual: Vec<[Vec<BTreeSet<bool>>; 2]> =
        schema_verdicts::<DenyingFlatteningPayloads>(&UNEVALUATED_TARGETS, &instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_flattened_optional_externally_tagged_enum_agrees_with_serde_on_buffered_payloads() {
    let instances: Vec<Value> = payload_instances()
        .into_iter()
        .chain(two_key_instances())
        .collect();
    let expected: Vec<[Vec<BTreeSet<bool>>; 2]> =
        serde_verdicts::<FlatteningOptionalPayloads>(&EVERY_TARGET, &instances);
    let actual: Vec<[Vec<BTreeSet<bool>>; 2]> =
        schema_verdicts::<FlatteningOptionalPayloads>(&EVERY_TARGET, &instances);
    assert_eq!(expected, actual);
}

#[test]
fn an_internally_tagged_payload_of_an_externally_tagged_enum_agrees_with_serde_on_buffered_payloads()
 {
    let instances: Vec<Value> = payload_instances()
        .into_iter()
        .map(|mut instance: Value| {
            let object = instance.as_object_mut().expect("object");
            object.remove("p");
            object.insert("t".to_string(), json!("V"));
            instance
        })
        .collect();
    let expected: Vec<[Vec<BTreeSet<bool>>; 2]> =
        serde_verdicts::<HoldingPayloads>(&EVERY_TARGET, &instances);
    let actual: Vec<[Vec<BTreeSet<bool>>; 2]> =
        schema_verdicts::<HoldingPayloads>(&EVERY_TARGET, &instances);
    assert_eq!(expected, actual);
}

#[test]
fn a_flattened_enum_of_unit_variants_agrees_with_serde_on_buffered_payloads() {
    let instances: Vec<Value> = vec![
        json!({"p": 1, "X": null}),
        json!({"p": 1, "X": {}}),
        json!({"p": 1, "X": {"a": 1}}),
        json!({"p": 1, "X": []}),
        json!({"p": 1, "X": {}, "Y": null}),
        json!({"p": 1, "X": "X"}),
    ];
    let expected: Vec<[Vec<BTreeSet<bool>>; 2]> =
        serde_verdicts::<FlatteningUnits>(&EVERY_TARGET, &instances);
    let actual: Vec<[Vec<BTreeSet<bool>>; 2]> =
        schema_verdicts::<FlatteningUnits>(&EVERY_TARGET, &instances);
    assert_eq!(expected, actual);
}

/// Read directly from the text, serde reads a `()` payload only from `null`: the enum's own
/// schema keeps `{"type": "null"}`. (A unit variant read directly is its name; serde also reads
/// `{"C": null}`, which the schema leaves out by design, see #525.)
#[test]
fn an_externally_tagged_enum_read_directly_agrees_with_serde_on_unit_payloads() {
    let instances: Vec<Value> = vec![json!({"C": {}}), json!({"U": null}), json!({"U": {}})];
    let expected: Vec<[Vec<BTreeSet<bool>>; 2]> =
        serde_verdicts::<Payloads>(&EVERY_TARGET, &instances);
    let actual: Vec<[Vec<BTreeSet<bool>>; 2]> =
        schema_verdicts::<Payloads>(&EVERY_TARGET, &instances);
    assert_eq!(expected, actual);
}

/// An externally tagged enum with a unit variant and a struct variant with an `Option` field.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum Small {
    C,
    D { x: u8, y: Option<u8> },
}

/// A parent flattening [`Small`] beside its own `p`: its document holds the enum's flattened
/// schema as `allOf[0]`.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningSmall {
    p: u8,
    #[serde(flatten)]
    small: Small,
}

#[test]
fn a_flattened_externally_tagged_enum_types_unit_and_struct_payloads_as_serde_reads_them() {
    let expected: Value = json!({
        "C": {"type": ["null", "object"], "additionalProperties": false},
        "D": {
            "anyOf": [
                {
                    "type": "object",
                    "properties": {
                        "x": {"type": "integer", "minimum": 0, "maximum": 255},
                        "y": {"type": "integer", "minimum": 0, "maximum": 255}
                    },
                    "required": ["x"]
                },
                {
                    "type": "array",
                    "prefixItems": [
                        {"type": "integer", "minimum": 0, "maximum": 255},
                        {"type": ["integer", "null"], "minimum": 0, "maximum": 255}
                    ],
                    "minItems": 2,
                    "maxItems": 2
                }
            ]
        }
    });
    let actual: Value =
        generated::<FlatteningSmall>(TargetDialect::Draft202012).to_value()["allOf"][0]["properties"]
            .clone();
    assert_eq!(expected, actual);
}

#[test]
fn a_flattened_struct_variant_on_draft_07_lists_its_positional_fields_under_items() {
    let expected: Value = json!({
        "type": "array",
        "items": [
            {"type": "integer", "minimum": 0, "maximum": 255},
            {"type": ["integer", "null"], "minimum": 0, "maximum": 255}
        ],
        "minItems": 2,
        "maxItems": 2
    });
    let actual: Value = generated::<FlatteningSmall>(TargetDialect::Draft07).to_value()["allOf"][0]
        ["properties"]["D"]["anyOf"][1]
        .clone();
    assert_eq!(expected, actual);
}

/// `OpenAPI` 3.0 cannot describe the positional array: a struct variant keeps only its object
/// there, as when read directly (stricter than serde, which also reads the array).
#[test]
fn a_flattened_struct_variant_on_openapi_30_is_its_object_only() {
    let expected: Value = json!({
        "type": "object",
        "properties": {
            "x": {"type": "number", "multipleOf": 1, "minimum": 0, "maximum": 255},
            "y": {"type": "number", "multipleOf": 1, "minimum": 0, "maximum": 255}
        },
        "required": ["x"]
    });
    let actual: Value = generated::<FlatteningSmall>(TargetDialect::OpenApi30).to_value()["allOf"]
        [0]["properties"]["D"]
        .clone();
    assert_eq!(expected, actual);
}

/// On `OpenAPI` 3.0 the model still agrees with serde on the object form and the unit payloads,
/// and rejects the array form serde reads.
#[test]
fn a_flattened_externally_tagged_enum_on_openapi_30_agrees_with_serde_except_on_the_array() {
    let instances: Vec<Value> = vec![
        json!({"p": 1, "C": null}),
        json!({"p": 1, "C": {}}),
        json!({"p": 1, "C": {"a": 1}}),
        json!({"p": 1, "D": {"x": 1}}),
        json!({"p": 1, "D": {"x": 1, "y": 2}}),
        json!({"p": 1, "D": {"y": 2}}),
        json!({"p": 1, "D": {"x": "s"}}),
        json!({"p": 1, "D": [1, 2]}),
    ];
    let expected: Vec<bool> = vec![true, true, false, true, true, false, false, false];
    let serde: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| {
            every_key_order(instance)
                .iter()
                .all(|text: &String| serde_json::from_str::<FlatteningSmall>(text).is_ok())
        })
        .collect();
    let model: Schema = Schema::from(
        generated::<FlatteningSmall>(TargetDialect::OpenApi30)
            .schema()
            .clone(),
    );
    let actual: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| json_schema_rs::validate(&model, instance).is_ok())
        .collect();
    // serde accepts the array; the schema is stricter there only.
    assert_eq!(
        (
            expected,
            vec![true, true, false, true, true, false, false, true]
        ),
        (actual, serde)
    );
}

fn read_option<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<u8>, D::Error> {
    Option::deserialize(deserializer)
}

/// Reads `Option<u8>` through `Option`'s own `Deserialize`.
mod plain_option {
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<u8>, D::Error> {
        super::read_option(deserializer)
    }
}

/// An externally tagged enum whose struct variants read an `Option` field through a function.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum ReadWith {
    W {
        x: u8,
        #[serde(deserialize_with = "read_option")]
        y: Option<u8>,
    },
    V {
        x: u8,
        #[serde(with = "plain_option")]
        y: Option<u8>,
    },
    E {
        x: u8,
        #[serde(default, deserialize_with = "read_option")]
        y: Option<u8>,
    },
}

/// A parent flattening [`ReadWith`] beside its own `p`.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningReadWith {
    p: u8,
    #[serde(flatten)]
    read_with: ReadWith,
}

#[test]
fn a_flattened_struct_variant_reading_an_option_through_a_function_agrees_with_serde() {
    // A defaulted `y` (`E`) is optional with `u8`'s schema, like a plain `Option` field: its map
    // form rejects `null`, which only the absent key stands for (DESIGN.md), so it is left out.
    let instances: Vec<Value> = ["W", "V", "E"]
        .into_iter()
        .flat_map(|variant: &str| {
            [
                json!({"x": 1, "y": null}),
                json!({"x": 1, "y": 2}),
                json!({"x": 1}),
                json!({"x": 1, "y": "s"}),
                json!([1, null]),
                json!([1, 2]),
                json!([1]),
                json!([1, "s"]),
            ]
            .map(|payload: Value| json!({"p": 1, variant: payload}))
        })
        .filter(|instance: &Value| instance["E"].get("y") != Some(&Value::Null))
        .collect();
    let expected: Vec<[Vec<BTreeSet<bool>>; 2]> =
        serde_verdicts::<FlatteningReadWith>(&EVERY_TARGET, &instances);
    let actual: Vec<[Vec<BTreeSet<bool>>; 2]> =
        schema_verdicts::<FlatteningReadWith>(&EVERY_TARGET, &instances);
    assert_eq!(expected, actual);
    // serde reads `null` through the function, and requires `y` without a default.
    let accepted: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| FlatteningReadWith::deserialize(instance).is_ok())
        .collect();
    let read: [bool; 8] = [true, true, false, false, true, true, false, false];
    let defaulted: [bool; 7] = [true, true, false, true, true, true, false];
    assert_eq!([&read[..], &read[..], &defaulted[..]].concat(), accepted);
}
