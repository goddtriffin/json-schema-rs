//! Integration test: units read from serde's buffered copy. Read from an owned copy (the fields
//! of a flattened struct that flattens nothing, the fields of an internally tagged variant, the
//! payloads of a flattened enum, and everything nested inside them), `()` and a unit variant's
//! value read an empty map as well as `null`, a unit struct an empty map or an empty sequence
//! too, and an externally tagged unit variant also its name as a key. Read from the text or a
//! borrowed copy (an untagged variant, a flattened map's values, the own fields of a flattened
//! struct that flattens) they read `null` only. The agreement tests run the same instances
//! through serde (from their text, in every order of their keys) and through the derived
//! schema, on every target the validator reads, for the 2020-12 model (`schema()`) and the
//! target document (`to_value()`) alike.

use json_schema_rs::{
    GeneratedSchema, JsonSchema, Registry, ReverseCodeGenError, ReverseCodeGenResult,
    ReverseCodeGenSettings, Schema, SchemaGenerator, TargetDialect, ToJsonSchema,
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

/// The document `T` generates for `target`.
fn generated<T: ToJsonSchema>(target: TargetDialect) -> GeneratedSchema {
    SchemaGenerator::new(ReverseCodeGenSettings {
        dialect: Some(target),
        ..ReverseCodeGenSettings::default()
    })
    .into_root_schema_for::<T>()
    .expect("schema")
}

/// Every order of `instance`'s keys, as JSON text (its values as `serde_json` writes them); the
/// text of `instance` itself when it is not an object.
fn every_key_order(instance: &Value) -> Vec<String> {
    let Some(object) = instance.as_object() else {
        return vec![instance.to_string()];
    };
    let entries: Vec<(&String, &Value)> = object.iter().collect();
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

/// The verdicts serde gives `T` from the text of each instance in every order of its keys.
fn serde_verdicts<T: for<'de> Deserialize<'de>>(instances: &[Value]) -> Vec<BTreeSet<bool>> {
    instances
        .iter()
        .map(|instance: &Value| {
            every_key_order(instance)
                .iter()
                .map(|text: &String| serde_json::from_str::<T>(text).is_ok())
                .collect()
        })
        .collect()
}

/// For each target, the verdicts of the model and of the document on each instance.
type TargetVerdicts = Vec<[Vec<BTreeSet<bool>>; 2]>;

/// For each target, whether the model and then the document of `T` accept each instance, each
/// verdict alone in a set, to compare with [`serde_verdicts`].
fn schema_verdicts<T: ToJsonSchema>(
    targets: &[TargetDialect],
    instances: &[Value],
) -> TargetVerdicts {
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

/// Whether serde (in every key order) and the schema of `T` (model and document, on every
/// target) agree on each instance; the instances are expected to be read the same in every
/// key order.
fn assert_agrees<T: for<'de> Deserialize<'de> + ToJsonSchema>(instances: &[Value]) {
    let verdicts: Vec<BTreeSet<bool>> = serde_verdicts::<T>(instances);
    let expected: TargetVerdicts = vec![[verdicts.clone(), verdicts]; EVERY_TARGET.len()];
    let actual: TargetVerdicts = schema_verdicts::<T>(&EVERY_TARGET, instances);
    assert_eq!(expected, actual);
}

/// The `$defs` keys of `T`'s 2020-12 document.
fn definition_names<T: ToJsonSchema>() -> Vec<String> {
    generated::<T>(TargetDialect::Draft202012).to_value()["$defs"]
        .as_object()
        .map_or_else(Vec::new, |definitions| {
            definitions.keys().cloned().collect()
        })
}

#[derive(Default, Deserialize, ToJsonSchema)]
struct UnitStruct;

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum Units {
    C,
    D { x: u8 },
}

#[derive(Deserialize, ToJsonSchema)]
enum ValueUnits {
    C,
    D,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Inner {
    e: Units,
    v: ValueUnits,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensInner {
    p: u8,
    #[serde(flatten)]
    i: Inner,
}

/// Instances of a flattened `Inner`: its enums read from the buffered copy.
fn inner_instances() -> Vec<Value> {
    vec![
        json!({"p": 1, "e": "C", "v": "C"}),
        json!({"p": 1, "e": {"C": null}, "v": "D"}),
        json!({"p": 1, "e": {"C": {}}, "v": "C"}),
        json!({"p": 1, "e": {"C": {"a": 1}}, "v": "C"}),
        json!({"p": 1, "e": {"C": []}, "v": "C"}),
        json!({"p": 1, "e": {"D": {"x": 1}}, "v": "C"}),
        json!({"p": 1, "e": "C", "v": {"D": {}}}),
        json!({"p": 1, "e": "C", "v": {"D": null}}),
        json!({"p": 1, "e": "C", "v": {"D": 1}}),
        json!({"p": 1, "e": "C", "v": {"E": {}}}),
        json!({"p": 1, "e": "C", "v": {"C": {}, "D": {}}}),
        json!({"p": 1, "e": "C", "v": "E"}),
    ]
}

#[test]
fn a_field_of_a_flattened_struct_reads_unit_variants_as_serde_reads_them_buffered() {
    assert_agrees::<FlattensInner>(&inner_instances());
}

#[test]
fn a_struct_read_directly_reads_unit_variants_as_their_names_only() {
    let instances: Vec<Value> = vec![
        json!({"e": "C", "v": "C"}),
        json!({"e": {"C": {}}, "v": "C"}),
        json!({"e": "C", "v": {"D": {}}}),
        json!({"e": {"D": {"x": 1}}, "v": "D"}),
    ];
    assert_agrees::<Inner>(&instances);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum UnitField {
    Un { u: () },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensUnitField {
    p: u8,
    #[serde(flatten)]
    e: UnitField,
}

#[test]
fn a_unit_field_of_a_flattened_struct_variant_reads_an_empty_object() {
    let instances: Vec<Value> = vec![
        json!({"p": 1, "Un": {"u": null}}),
        json!({"p": 1, "Un": {"u": {}}}),
        json!({"p": 1, "Un": {"u": {"a": 1}}}),
        json!({"p": 1, "Un": {"u": []}}),
        json!({"p": 1, "Un": {"u": 0}}),
        json!({"p": 1, "Un": [null]}),
        json!({"p": 1, "Un": [{}]}),
        json!({"p": 1, "Un": [[]]}),
        json!({"p": 1, "Un": {}}),
    ];
    assert_agrees::<FlattensUnitField>(&instances);
}

#[derive(Deserialize, ToJsonSchema)]
enum HoldsUnitStruct {
    N(UnitStruct),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensHoldsUnitStruct {
    p: u8,
    #[serde(flatten)]
    n: HoldsUnitStruct,
}

#[test]
fn a_unit_struct_payload_of_a_flattened_enum_reads_an_empty_object_or_array() {
    let instances: Vec<Value> = vec![
        json!({"p": 1, "N": null}),
        json!({"p": 1, "N": {}}),
        json!({"p": 1, "N": []}),
        json!({"p": 1, "N": {"a": 1}}),
        json!({"p": 1, "N": [null]}),
        json!({"p": 1, "N": 0}),
    ];
    assert_agrees::<FlattensHoldsUnitStruct>(&instances);
}

#[test]
fn a_unit_struct_read_directly_reads_null_only() {
    let instances: Vec<Value> = vec![json!(null), json!({}), json!([]), json!(0)];
    assert_agrees::<UnitStruct>(&instances);
}

#[test]
fn an_enum_read_directly_reads_a_unit_struct_payload_as_null_only() {
    let instances: Vec<Value> = vec![json!({"N": null}), json!({"N": {}}), json!({"N": []})];
    assert_agrees::<HoldsUnitStruct>(&instances);
}

/// Every container that passes the buffered copy on to what it holds, each defaulted so an
/// instance names only the leaf it tests.
#[derive(Default, Deserialize, ToJsonSchema)]
#[serde(default)]
struct Leaves {
    v: Vec<()>,
    o: Option<()>,
    s: UnitStruct,
    t: Pair,
    b: Box<()>,
    n: NewUnit,
    m: BTreeMap<String, Option<UnitStruct>>,
}

#[derive(Default, Deserialize, ToJsonSchema)]
struct NewUnit(());

#[derive(Default, Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Pair(u8, ());

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensLeaves {
    p: u8,
    #[serde(flatten)]
    l: Leaves,
}

/// Instances of `Leaves` (with `extra` merged in), each naming at most one leaf.
fn leaves_instances(extra: &Value) -> Vec<Value> {
    let leaves: Vec<(&str, Value)> = vec![
        ("v", json!([null])),
        ("o", json!(null)),
        ("s", json!(null)),
        ("t", json!([1, null])),
        ("b", json!(null)),
        ("n", json!(null)),
        ("v", json!([{}])),
        ("v", json!([null, {}])),
        ("v", json!([[]])),
        ("o", json!({})),
        ("o", json!([])),
        ("s", json!({})),
        ("s", json!([])),
        ("s", json!([1])),
        ("s", json!({"a": 1})),
        ("t", json!([1, {}])),
        ("t", json!([1, {"a": 1}])),
        ("b", json!({})),
        ("b", json!([])),
        ("n", json!({})),
        ("n", json!([])),
        ("m", json!({"k": {}})),
        ("m", json!({"k": []})),
        ("m", json!({"k": 1})),
    ];
    std::iter::once(None)
        .chain(leaves.into_iter().map(Some))
        .map(|leaf: Option<(&str, Value)>| {
            let mut instance: Value = json!({});
            let object = instance.as_object_mut().expect("object");
            if let Some((key, value)) = leaf {
                object.insert(key.to_string(), value);
            }
            object.extend(extra.as_object().expect("object").clone());
            instance
        })
        .collect()
}

#[test]
fn the_fields_of_a_flattened_struct_read_units_inside_every_container_buffered() {
    let instances: Vec<Value> = leaves_instances(&json!({"p": 1}));
    assert_agrees::<FlattensLeaves>(&instances);
}

#[test]
fn a_struct_read_directly_reads_units_inside_every_container_as_null_only() {
    assert_agrees::<Leaves>(&leaves_instances(&json!({})));
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum Internal {
    S { u: () },
    W(Leaves),
    N(UnitStruct),
    E,
}

#[test]
fn an_internally_tagged_enum_reads_its_variants_fields_buffered() {
    let instances: Vec<Value> = leaves_instances(&json!({"t": "W"}))
        .into_iter()
        .chain([
            json!({"t": "S", "u": null}),
            json!({"t": "S", "u": {}}),
            json!({"t": "S", "u": []}),
            json!({"t": "S"}),
            json!({"t": "N"}),
            json!({"t": "N", "a": 1}),
            json!({"t": "E"}),
            json!({"t": "E", "a": 1}),
        ])
        .collect();
    assert_agrees::<Internal>(&instances);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum Untagged {
    V { u: () },
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum WithUntaggedVariant {
    S {
        u: (),
    },
    #[serde(untagged)]
    V {
        w: (),
    },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensUntagged {
    p: u8,
    #[serde(flatten)]
    u: Untagged,
}

#[test]
fn an_untagged_enum_reads_its_variants_from_a_borrowed_copy_even_flattened() {
    let instances: Vec<Value> = vec![
        json!({"p": 1, "u": null}),
        json!({"p": 1, "u": {}}),
        json!({"p": 1, "u": []}),
    ];
    assert_agrees::<FlattensUntagged>(&instances);
}

#[test]
fn an_untagged_variant_reads_null_only_where_a_tagged_one_reads_an_empty_object() {
    let instances: Vec<Value> = vec![
        json!({"t": "S", "u": {}}),
        json!({"t": "S", "u": null}),
        json!({"w": null}),
        json!({"w": {}}),
    ];
    assert_agrees::<WithUntaggedVariant>(&instances);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Nested {
    l: u8,
}

/// A struct that flattens: serde reads its own fields from a borrowed copy when it is flattened.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Mid {
    u: (),
    e: Units,
    #[serde(flatten)]
    n: Nested,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensMid {
    p: u8,
    #[serde(flatten)]
    m: Mid,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsMid {
    m: Mid,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensHoldsMid {
    p: u8,
    #[serde(flatten)]
    h: HoldsMid,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensMap {
    p: u8,
    #[serde(flatten)]
    m: BTreeMap<String, Option<()>>,
}

/// Instances of `Mid` (with `extra` merged in).
fn mid_instances(extra: &Value) -> Vec<Value> {
    [
        json!({"u": null, "e": "C", "l": 1}),
        json!({"u": {}, "e": "C", "l": 1}),
        json!({"u": null, "e": {"C": {}}, "l": 1}),
        json!({"u": [], "e": "C", "l": 1}),
    ]
    .into_iter()
    .map(|mut instance: Value| {
        let object = instance.as_object_mut().expect("object");
        object.extend(extra.as_object().expect("object").clone());
        instance
    })
    .collect()
}

#[test]
fn a_flattened_struct_that_flattens_reads_its_own_fields_strictly() {
    assert_agrees::<FlattensMid>(&mid_instances(&json!({"p": 1})));
}

#[test]
fn a_struct_that_flattens_reads_its_own_fields_buffered_as_a_buffered_value() {
    let instances: Vec<Value> = mid_instances(&json!({}))
        .into_iter()
        .map(|mid: Value| json!({"p": 1, "m": mid}))
        .collect();
    assert_agrees::<FlattensHoldsMid>(&instances);
}

#[test]
fn a_flattened_map_reads_its_values_strictly() {
    let instances: Vec<Value> = vec![
        json!({"p": 1}),
        json!({"p": 1, "k": null}),
        json!({"p": 1, "k": {}}),
        json!({"p": 1, "k": []}),
    ];
    assert_agrees::<FlattensMap>(&instances);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t", content = "c")]
enum Adjacent {
    C,
    S(UnitStruct),
    U(()),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensAdjacent {
    p: u8,
    #[serde(flatten)]
    a: Adjacent,
}

#[test]
fn a_flattened_adjacently_tagged_enum_reads_unit_payloads_buffered_but_unit_variants_as_null() {
    let instances: Vec<Value> = vec![
        json!({"p": 1, "t": "C"}),
        json!({"p": 1, "t": "C", "c": null}),
        json!({"p": 1, "t": "C", "c": {}}),
        json!({"p": 1, "t": "S", "c": null}),
        json!({"p": 1, "t": "S", "c": {}}),
        json!({"p": 1, "t": "S", "c": []}),
        json!({"p": 1, "t": "S", "c": [1]}),
        json!({"p": 1, "t": "U", "c": null}),
        json!({"p": 1, "t": "U", "c": {}}),
        json!({"p": 1, "t": "U", "c": []}),
    ];
    assert_agrees::<FlattensAdjacent>(&instances);
}

#[test]
fn an_adjacently_tagged_enum_read_directly_reads_unit_payloads_as_null() {
    let instances: Vec<Value> = vec![
        json!({"t": "C"}),
        json!({"t": "S", "c": null}),
        json!({"t": "U", "c": null}),
        json!({"t": "C", "c": {}}),
    ];
    assert_agrees::<Adjacent>(&instances);
}

/// serde buffers the content of an adjacently tagged enum read from text only when it comes
/// before the tag; the schema cannot see key order, so it rejects what serde reads in only
/// some orders.
#[test]
fn an_adjacently_tagged_enum_read_directly_rejects_payloads_serde_reads_only_before_the_tag() {
    let instances: Vec<Value> = vec![
        json!({"t": "U", "c": {}}),
        json!({"t": "S", "c": {}}),
        json!({"t": "S", "c": []}),
    ];
    let expected: (Vec<BTreeSet<bool>>, TargetVerdicts) = (
        vec![BTreeSet::from([false, true]); 3],
        vec![
            [
                vec![BTreeSet::from([false]); 3],
                vec![BTreeSet::from([false]); 3]
            ];
            EVERY_TARGET.len()
        ],
    );
    let actual: (Vec<BTreeSet<bool>>, TargetVerdicts) = (
        serde_verdicts::<Adjacent>(&instances),
        schema_verdicts::<Adjacent>(&EVERY_TARGET, &instances),
    );
    assert_eq!(expected, actual);
}

/// A recursive type read buffered: its buffered definition refers to itself.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Tree {
    u: (),
    kids: Vec<Tree>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensTree {
    p: u8,
    #[serde(flatten)]
    t: Tree,
    direct: Option<Box<Tree>>,
}

#[test]
fn a_recursive_type_read_both_ways_agrees_with_serde_at_every_depth() {
    let instances: Vec<Value> = vec![
        json!({"p": 1, "u": {}, "kids": [{"u": {}, "kids": [{"u": {}, "kids": []}]}]}),
        json!({"p": 1, "u": null, "kids": [{"u": null, "kids": [{"u": [], "kids": []}]}]}),
        json!({"p": 1, "u": null, "kids": [], "direct": {"u": null, "kids": [{"u": null, "kids": []}]}}),
        json!({"p": 1, "u": null, "kids": [], "direct": {"u": null, "kids": [{"u": {}, "kids": []}]}}),
        json!({"p": 1, "u": null, "kids": [], "direct": {"u": {}, "kids": []}}),
    ];
    assert_agrees::<FlattensTree>(&instances);
}

#[test]
fn a_type_read_both_ways_has_a_buffered_definition_beside_its_own() {
    let expected: Vec<String> = vec!["Tree".to_string(), "TreeBuffered".to_string()];
    let actual: Vec<String> = definition_names::<FlattensTree>();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Linked {
    n: u8,
    next: Option<Box<Linked>>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensLinked {
    p: u8,
    #[serde(flatten)]
    l: Linked,
    direct: Option<Linked>,
}

#[test]
fn a_type_serde_reads_alike_both_ways_keeps_one_definition() {
    let expected: Vec<String> = vec!["Linked".to_string()];
    let actual: Vec<String> = definition_names::<FlattensLinked>();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsUnitsBothWays {
    d: Units,
    #[serde(flatten)]
    i: Inner,
}

#[test]
fn an_enum_read_both_ways_reads_unit_variants_as_serde_does_in_each_position() {
    let instances: Vec<Value> = vec![
        json!({"d": "C", "e": "C", "v": "C"}),
        json!({"d": "C", "e": {"C": {}}, "v": "C"}),
        json!({"d": {"C": {}}, "e": "C", "v": "C"}),
        json!({"d": {"D": {"x": 1}}, "e": {"D": {"x": 1}}, "v": "C"}),
    ];
    assert_agrees::<HoldsUnitsBothWays>(&instances);
}

#[test]
fn an_enum_read_both_ways_has_a_buffered_definition_beside_its_own() {
    let expected: Vec<String> = vec![
        "Units".to_string(),
        "UnitsBuffered".to_string(),
        "ValueUnits".to_string(),
    ];
    let actual: Vec<String> = definition_names::<HoldsUnitsBothWays>();
    assert_eq!(expected, actual);
}

/// On `OpenAPI` 3.0 the model agrees with serde on buffered units too.
#[test]
fn buffered_units_on_openapi_30_agree_with_serde() {
    fn model_verdicts<T: ToJsonSchema>(instances: &[Value]) -> Vec<BTreeSet<bool>> {
        let model: Schema = Schema::from(generated::<T>(TargetDialect::OpenApi30).schema().clone());
        instances
            .iter()
            .map(|instance: &Value| {
                BTreeSet::from([json_schema_rs::validate(&model, instance).is_ok()])
            })
            .collect()
    }
    let inner: Vec<Value> = inner_instances();
    let unit_field: Vec<Value> = vec![
        json!({"p": 1, "Un": {"u": null}}),
        json!({"p": 1, "Un": {"u": {}}}),
        json!({"p": 1, "Un": {"u": []}}),
    ];
    let holds: Vec<Value> = vec![
        json!({"p": 1, "N": null}),
        json!({"p": 1, "N": {}}),
        json!({"p": 1, "N": []}),
        json!({"p": 1, "N": [1]}),
        json!({"p": 1, "N": {"a": 1}}),
    ];
    let expected: [Vec<BTreeSet<bool>>; 3] = [
        serde_verdicts::<FlattensInner>(&inner),
        serde_verdicts::<FlattensUnitField>(&unit_field),
        serde_verdicts::<FlattensHoldsUnitStruct>(&holds),
    ];
    let actual: [Vec<BTreeSet<bool>>; 3] = [
        model_verdicts::<FlattensInner>(&inner),
        model_verdicts::<FlattensUnitField>(&unit_field),
        model_verdicts::<FlattensHoldsUnitStruct>(&holds),
    ];
    assert_eq!(expected, actual);
}

/// A `from` type that holds itself, so it has a definition of its own; serde reads it alike
/// from the text and from a buffered copy.
#[derive(Deserialize, ToJsonSchema)]
#[serde(from = "Vec<Nest>")]
#[expect(dead_code)]
struct Nest {
    n: usize,
}

impl From<Vec<Nest>> for Nest {
    fn from(nests: Vec<Nest>) -> Self {
        Self { n: nests.len() }
    }
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TaggedNest {
    V { g: Nest },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsNestBothWays {
    d: Nest,
    i: TaggedNest,
}

#[test]
fn a_recursive_from_type_serde_reads_alike_both_ways_keeps_one_definition() {
    let expected: Vec<String> = vec!["Nest".to_string(), "TaggedNest".to_string()];
    let actual: Vec<String> = definition_names::<HoldsNestBothWays>();
    assert_eq!(expected, actual);
}

#[test]
fn a_recursive_from_type_read_both_ways_agrees_with_serde() {
    let instances: Vec<Value> = vec![
        json!({"d": [[], [[]]], "i": {"t": "V", "g": [[]]}}),
        json!({"d": [], "i": {"t": "V", "g": {}}}),
        json!({"d": [1], "i": {"t": "V", "g": []}}),
    ];
    assert_agrees::<HoldsNestBothWays>(&instances);
}

/// Two values as an object, read by a hand-written impl that passes the generator on, so no
/// named type stands between a `from` type and itself.
#[derive(Deserialize)]
struct Both<A, B> {
    #[expect(dead_code)]
    a: A,
    #[expect(dead_code)]
    b: B,
}

impl<A: ToJsonSchema, B: ToJsonSchema> ToJsonSchema for Both<A, B> {
    fn json_schema() -> ReverseCodeGenResult {
        SchemaGenerator::default()
            .into_root_schema_for::<Self>()
            .map(GeneratedSchema::into_schema)
    }

    fn json_schema_with(generator: &mut SchemaGenerator) -> JsonSchema {
        let a: JsonSchema = A::json_schema_with(generator);
        let b: JsonSchema = B::json_schema_with(generator);
        serde_json::from_value(json!({
            "type": "object",
            "properties": {"a": a, "b": b},
            "required": ["a", "b"],
        }))
        .expect("schema")
    }
}

/// A `from` type that holds itself beside a unit, which serde reads from an empty map too
/// only from a buffered copy.
#[derive(Deserialize, ToJsonSchema)]
#[serde(from = "Vec<Both<UnitNest, ()>>")]
#[expect(dead_code)]
struct UnitNest {
    n: usize,
}

impl From<Vec<Both<UnitNest, ()>>> for UnitNest {
    fn from(nests: Vec<Both<UnitNest, ()>>) -> Self {
        Self { n: nests.len() }
    }
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TaggedUnitNest {
    V { g: UnitNest },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsUnitNestBothWays {
    d: UnitNest,
    i: TaggedUnitNest,
}

#[test]
fn a_recursive_from_type_read_differently_both_ways_has_a_buffered_definition_beside_its_own() {
    let expected: Vec<String> = vec![
        "TaggedUnitNest".to_string(),
        "UnitNest".to_string(),
        "UnitNestBuffered".to_string(),
    ];
    let actual: Vec<String> = definition_names::<HoldsUnitNestBothWays>();
    assert_eq!(expected, actual);
}

#[test]
fn a_recursive_from_type_read_differently_both_ways_agrees_with_serde() {
    let instances: Vec<Value> = vec![
        json!({"d": [{"a": [], "b": null}], "i": {"t": "V", "g": [{"a": [], "b": null}]}}),
        json!({"d": [{"a": [], "b": {}}], "i": {"t": "V", "g": [{"a": [], "b": null}]}}),
        json!({"d": [{"a": [], "b": null}], "i": {"t": "V", "g": [{"a": [], "b": {}}]}}),
        json!({"d": [], "i": {"t": "V", "g": [{"a": [{"a": [], "b": {}}], "b": {}}]}}),
        json!({"d": [{"a": [{"a": [], "b": {}}], "b": null}], "i": {"t": "V", "g": []}}),
    ];
    assert_agrees::<HoldsUnitNestBothWays>(&instances);
}

/// A type named like another type's buffered definition, read only from a buffered copy.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct LeafBuffered {
    n: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Leaf {
    u: (),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TaggedLeaves {
    V { l: Leaf, b: LeafBuffered },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsLeaves {
    d: Leaf,
    i: TaggedLeaves,
}

#[test]
fn a_type_read_only_buffered_keeps_its_own_name_before_a_buffered_definition() {
    let expected: Vec<String> = vec![
        "Leaf".to_string(),
        "LeafBuffered".to_string(),
        "LeafBuffered0".to_string(),
        "TaggedLeaves".to_string(),
    ];
    let generated: GeneratedSchema = generated::<HoldsLeaves>(TargetDialect::Draft202012);
    let document: Value = generated.to_value();
    let actual: Vec<String> = document["$defs"]
        .as_object()
        .map_or_else(Vec::new, |definitions| {
            definitions.keys().cloned().collect()
        });
    assert_eq!(expected, actual);
    // The user's type keeps the bare name: it is the one with `n`.
    assert_eq!(
        json!({"type": "integer", "minimum": 0, "maximum": 255}),
        document["$defs"]["LeafBuffered"]["properties"]["n"]
    );
}

#[test]
fn a_type_read_only_buffered_beside_a_type_read_both_ways_agrees_with_serde() {
    let instances: Vec<Value> = vec![
        json!({"d": {"u": null}, "i": {"t": "V", "l": {"u": {}}, "b": {"n": 1}}}),
        json!({"d": {"u": {}}, "i": {"t": "V", "l": {"u": null}, "b": {"n": 1}}}),
        json!({"d": {"u": null}, "i": {"t": "V", "l": {"u": null}, "b": {"u": null}}}),
    ];
    assert_agrees::<HoldsLeaves>(&instances);
}

// Types with `$id` (schema resources and fragment-only anchors) read from a buffered copy: the
// position refers to a lenient copy without the identifier, unless serde reads the type alike
// both ways.

/// For `inline_subschemas` off and on, each target's model and document: whether the registry
/// resolves every ref, then whether each instance is accepted (to compare with serde).
fn resolved_verdicts<T: ToJsonSchema>(
    settings: &ReverseCodeGenSettings,
    instances: &[Value],
) -> Vec<[Result<Vec<bool>, String>; 2]> {
    let mut verdicts: Vec<[Result<Vec<bool>, String>; 2]> = Vec::new();
    for inline_subschemas in [false, true] {
        for target in EVERY_TARGET {
            let generated: GeneratedSchema = SchemaGenerator::new(ReverseCodeGenSettings {
                dialect: Some(target),
                inline_subschemas,
                ..settings.clone()
            })
            .into_root_schema_for::<T>()
            .expect("schema");
            let model: Schema = Schema::from(generated.schema().clone());
            let text: String = generated.to_value().to_string();
            let document: Schema = Schema::try_from(text.as_str()).expect("parse");
            verdicts.push([&model, &document].map(|schema: &Schema| {
                Registry::new(schema).map_err(|errors| format!("{:?}", errors.into_vec()))?;
                Ok(instances
                    .iter()
                    .map(|instance: &Value| json_schema_rs::validate(schema, instance).is_ok())
                    .collect())
            }));
        }
    }
    verdicts
}

/// Whether serde (from the text of every instance, in every key order) and the schema of `T`
/// agree on each instance, with no ref left dangling, on every target, model and document,
/// with `inline_subschemas` off and on; instances are expected to read alike in every order.
fn assert_agrees_and_resolves<T: for<'de> Deserialize<'de> + ToJsonSchema>(
    settings: &ReverseCodeGenSettings,
    instances: &[Value],
) {
    let serde: Vec<bool> = serde_verdicts::<T>(instances)
        .into_iter()
        .map(|verdicts: BTreeSet<bool>| {
            assert_eq!(1, verdicts.len(), "serde reads every key order alike");
            verdicts.contains(&true)
        })
        .collect();
    let expected: Vec<[Result<Vec<bool>, String>; 2]> =
        vec![[Ok(serde.clone()), Ok(serde)]; 2 * EVERY_TARGET.len()];
    let actual: Vec<[Result<Vec<bool>, String>; 2]> = resolved_verdicts::<T>(settings, instances);
    assert_eq!(expected, actual);
}

/// How many times the document of `T` on `target` declares `identifier` (as `$id`, `id` or
/// `$anchor`).
fn declarations<T: ToJsonSchema>(target: TargetDialect, identifier: &str) -> usize {
    fn count(value: &Value, identifier: &str) -> usize {
        match value {
            Value::Object(object) => object
                .iter()
                .map(|(key, value): (&String, &Value)| {
                    usize::from(
                        ["$id", "id", "$anchor"].contains(&key.as_str())
                            && value.as_str() == Some(identifier),
                    ) + count(value, identifier)
                })
                .sum(),
            Value::Array(items) => items
                .iter()
                .map(|item: &Value| count(item, identifier))
                .sum(),
            _ => 0,
        }
    }
    count(&generated::<T>(target).to_value(), identifier)
}

#[derive(Deserialize, ToJsonSchema)]
#[json_schema(id = "https://example.com/r")]
#[expect(dead_code)]
struct UnitResource {
    u: (),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TagsUnitResource {
    V { r: UnitResource },
}

/// Instances of `TagsUnitResource`'s `V`, with the resource at `r`.
fn unit_resource_instances() -> Vec<Value> {
    vec![
        json!({"t": "V", "r": {"u": null}}),
        json!({"t": "V", "r": {"u": {}}}),
        json!({"t": "V", "r": {"u": []}}),
        json!({"t": "V", "r": {"u": {"a": 1}}}),
        json!({"t": "V", "r": {"u": 1}}),
        json!({"t": "V", "r": {}}),
        json!({"t": "V", "r": null}),
    ]
}

#[test]
fn a_resource_read_from_a_buffered_copy_reads_units_as_serde_reads_them_buffered() {
    assert_agrees_and_resolves::<TagsUnitResource>(
        &ReverseCodeGenSettings::default(),
        &unit_resource_instances(),
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsUnitResourceBothWays {
    d: UnitResource,
    i: TagsUnitResource,
}

#[test]
fn a_resource_read_both_ways_reads_units_as_serde_does_in_each_position() {
    let instances: Vec<Value> = vec![
        json!({"d": {"u": null}, "i": {"t": "V", "r": {"u": {}}}}),
        json!({"d": {"u": null}, "i": {"t": "V", "r": {"u": null}}}),
        json!({"d": {"u": {}}, "i": {"t": "V", "r": {"u": {}}}}),
        json!({"d": {"u": []}, "i": {"t": "V", "r": {"u": null}}}),
    ];
    assert_agrees_and_resolves::<HoldsUnitResourceBothWays>(
        &ReverseCodeGenSettings::default(),
        &instances,
    );
}

#[test]
fn a_resource_read_both_ways_has_a_buffered_definition_without_its_id_beside_it() {
    let expected: (Vec<String>, Vec<usize>) = (
        vec![
            "TagsUnitResource".to_string(),
            "UnitResource".to_string(),
            "UnitResourceBuffered".to_string(),
        ],
        vec![1; EVERY_TARGET.len()],
    );
    let actual: (Vec<String>, Vec<usize>) = (
        definition_names::<HoldsUnitResourceBothWays>(),
        EVERY_TARGET
            .iter()
            .map(|&target: &TargetDialect| {
                declarations::<HoldsUnitResourceBothWays>(target, "https://example.com/r")
            })
            .collect(),
    );
    assert_eq!(expected, actual);
}

/// No position reads the resource as itself, but the resource is still emitted with its `$id`
/// beside the lenient copy, so a `$ref` to its URI resolves.
#[test]
fn a_resource_read_only_from_a_buffered_copy_still_declares_its_id_once() {
    let expected: Vec<usize> = vec![1; EVERY_TARGET.len()];
    let actual: Vec<usize> = EVERY_TARGET
        .iter()
        .map(|&target: &TargetDialect| {
            declarations::<TagsUnitResource>(target, "https://example.com/r")
        })
        .collect();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[json_schema(id = "https://example.com/plain")]
#[expect(dead_code)]
struct PlainResource {
    n: u8,
    s: Option<String>,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TagsPlainResource {
    V {
        r: PlainResource,
        d: Option<PlainResource>,
    },
}

#[test]
fn a_resource_serde_reads_alike_both_ways_keeps_only_the_resource() {
    let expected: (Vec<String>, [Value; 2]) = (
        vec!["PlainResource".to_string()],
        [
            json!({"$ref": "#/$defs/PlainResource"}),
            json!({"$ref": "#/$defs/PlainResource"}),
        ],
    );
    let document: Value = generated::<TagsPlainResource>(TargetDialect::Draft202012).to_value();
    let actual: (Vec<String>, [Value; 2]) = (
        definition_names::<TagsPlainResource>(),
        [
            document["properties"]["r"].clone(),
            document["properties"]["d"].clone(),
        ],
    );
    assert_eq!(expected, actual);
}

#[test]
fn a_resource_serde_reads_alike_both_ways_agrees_with_serde() {
    let instances: Vec<Value> = vec![
        json!({"t": "V", "r": {"n": 1}}),
        json!({"t": "V", "r": {"n": 1, "s": "x"}}),
        json!({"t": "V", "r": {"n": 1}, "d": {"n": 2, "s": "x"}}),
        json!({"t": "V", "r": {"n": 256}}),
        json!({"t": "V", "r": {}}),
    ];
    assert_agrees_and_resolves::<TagsPlainResource>(&ReverseCodeGenSettings::default(), &instances);
}

#[derive(Default, Deserialize, ToJsonSchema)]
#[json_schema(id = "#anchored")]
#[expect(dead_code)]
struct Anchored {
    s: UnitStruct,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TagsAnchored {
    V { a: Anchored },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsAnchoredBothWays {
    d: Anchored,
    i: TagsAnchored,
}

/// Instances of `HoldsAnchoredBothWays`: `d` reads its unit struct as `null` only, `i` from a
/// buffered copy.
fn anchored_instances() -> Vec<Value> {
    let mut instances: Vec<Value> = Vec::new();
    for unit in [
        json!(null),
        json!({}),
        json!([]),
        json!([1]),
        json!({"a": 1}),
    ] {
        instances.push(json!({"d": {"s": null}, "i": {"t": "V", "a": {"s": unit}}}));
        instances.push(json!({"d": {"s": unit}, "i": {"t": "V", "a": {"s": null}}}));
    }
    instances
}

#[test]
fn an_anchor_read_both_ways_reads_units_as_serde_does_in_each_position() {
    assert_agrees_and_resolves::<HoldsAnchoredBothWays>(
        &ReverseCodeGenSettings::default(),
        &anchored_instances(),
    );
}

#[test]
fn an_anchor_under_a_custom_definitions_path_reads_units_as_serde_does_in_each_position() {
    assert_agrees_and_resolves::<HoldsAnchoredBothWays>(
        &ReverseCodeGenSettings {
            definitions_path: Some("/schemas".to_string()),
            ..ReverseCodeGenSettings::default()
        },
        &anchored_instances(),
    );
}

#[test]
fn an_anchor_read_both_ways_is_declared_once_beside_its_buffered_definition() {
    let expected: (Vec<String>, Vec<usize>) = (
        vec![
            "Anchored".to_string(),
            "AnchoredBuffered".to_string(),
            "TagsAnchored".to_string(),
            "UnitStruct".to_string(),
            "UnitStructBuffered".to_string(),
        ],
        vec![1; EVERY_TARGET.len()],
    );
    let actual: (Vec<String>, Vec<usize>) = (
        definition_names::<HoldsAnchoredBothWays>(),
        EVERY_TARGET
            .iter()
            .map(|&target: &TargetDialect| {
                let anchor: &str = if matches!(
                    target,
                    TargetDialect::Draft201909
                        | TargetDialect::Draft202012
                        | TargetDialect::OpenApi31
                ) {
                    "anchored"
                } else {
                    "#anchored"
                };
                declarations::<HoldsAnchoredBothWays>(target, anchor)
            })
            .collect(),
    );
    assert_eq!(expected, actual);
}

#[test]
fn an_anchor_read_only_from_a_buffered_copy_agrees_with_serde() {
    let instances: Vec<Value> = [json!(null), json!({}), json!([]), json!([1])]
        .into_iter()
        .map(|unit: Value| json!({"t": "V", "a": {"s": unit}}))
        .collect();
    assert_agrees_and_resolves::<TagsAnchored>(&ReverseCodeGenSettings::default(), &instances);
}

/// A resource holding a nested resource and an anchor, each of which holds a unit.
#[derive(Deserialize, ToJsonSchema)]
#[json_schema(id = "https://example.com/outer")]
#[expect(dead_code)]
struct OuterResource {
    r: UnitResource,
    a: Anchored,
    p: PlainResource,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TagsOuterResource {
    V { o: OuterResource },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsOuterResourceBothWays {
    d: OuterResource,
    i: TagsOuterResource,
}

#[test]
fn nested_resources_and_anchors_read_both_ways_agree_with_serde() {
    let outer = |u: Value, s: Value| json!({"r": {"u": u}, "a": {"s": s}, "p": {"n": 1}});
    let mut instances: Vec<Value> = Vec::new();
    for (u, s) in [
        (json!(null), json!(null)),
        (json!({}), json!(null)),
        (json!(null), json!({})),
        (json!(null), json!([])),
        (json!([]), json!(null)),
    ] {
        instances.push(json!({"d": outer(json!(null), json!(null)), "i": {"t": "V", "o": outer(u.clone(), s.clone())}}));
        instances
            .push(json!({"d": outer(u, s), "i": {"t": "V", "o": outer(json!(null), json!(null))}}));
    }
    assert_agrees_and_resolves::<HoldsOuterResourceBothWays>(
        &ReverseCodeGenSettings::default(),
        &instances,
    );
}

#[test]
fn nested_resources_and_anchors_read_both_ways_are_declared_once() {
    let expected: Vec<[usize; 3]> = vec![[1, 1, 1]; EVERY_TARGET.len()];
    let actual: Vec<[usize; 3]> = EVERY_TARGET
        .iter()
        .map(|&target: &TargetDialect| {
            [
                "https://example.com/outer",
                "https://example.com/r",
                "https://example.com/plain",
            ]
            .map(|id: &str| declarations::<HoldsOuterResourceBothWays>(target, id))
        })
        .collect();
    assert_eq!(expected, actual);
}

/// A recursive resource that holds a unit at every depth.
#[derive(Deserialize, ToJsonSchema)]
#[json_schema(id = "https://example.com/tree")]
#[expect(dead_code)]
struct ResourceTree {
    u: (),
    kids: Vec<ResourceTree>,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TagsResourceTree {
    V {
        tree: ResourceTree,
        direct: Option<Box<TagsResourceTree>>,
    },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsResourceTreeBothWays {
    d: ResourceTree,
    i: TagsResourceTree,
}

#[test]
fn a_recursive_resource_read_both_ways_agrees_with_serde_at_every_depth() {
    let leaf = |u: Value| json!({"u": u, "kids": []});
    let instances: Vec<Value> = vec![
        json!({"d": leaf(json!(null)), "i": {"t": "V", "tree": {"u": {}, "kids": [{"u": [], "kids": [leaf(json!({}))]}]}}}),
        json!({"d": {"u": null, "kids": [leaf(json!({}))]}, "i": {"t": "V", "tree": leaf(json!(null))}}),
        json!({"d": leaf(json!(null)), "i": {"t": "V", "tree": leaf(json!(null)), "direct": {"t": "V", "tree": leaf(json!({}))}}}),
        json!({"d": leaf(json!(null)), "i": {"t": "V", "tree": {"u": null, "kids": [leaf(json!(1))]}}}),
    ];
    assert_agrees_and_resolves::<HoldsResourceTreeBothWays>(
        &ReverseCodeGenSettings::default(),
        &instances,
    );
}

/// A resource at the document root that serde also reads from a buffered copy inside itself.
#[derive(Deserialize, ToJsonSchema)]
#[json_schema(id = "https://example.com/root")]
#[expect(dead_code)]
struct RootResource {
    u: (),
    i: Option<Box<TagsRootResource>>,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TagsRootResource {
    V { r: RootResource },
}

#[test]
fn a_root_resource_read_from_a_buffered_copy_inside_itself_agrees_with_serde() {
    let instances: Vec<Value> = vec![
        json!({"u": null}),
        json!({"u": {}}),
        json!({"u": null, "i": {"t": "V", "r": {"u": {}}}}),
        json!({"u": null, "i": {"t": "V", "r": {"u": [], "i": {"t": "V", "r": {"u": {}}}}}}),
        json!({"u": null, "i": {"t": "V", "r": {"u": 1}}}),
    ];
    assert_agrees_and_resolves::<RootResource>(&ReverseCodeGenSettings::default(), &instances);
}

#[test]
fn a_root_resource_read_from_a_buffered_copy_inside_itself_declares_its_id_once() {
    let expected: (Vec<String>, Vec<usize>) = (
        vec![
            "RootResourceBuffered".to_string(),
            "TagsRootResource".to_string(),
            "TagsRootResourceBuffered".to_string(),
        ],
        vec![1; EVERY_TARGET.len()],
    );
    let actual: (Vec<String>, Vec<usize>) = (
        definition_names::<RootResource>(),
        EVERY_TARGET
            .iter()
            .map(|&target: &TargetDialect| {
                declarations::<RootResource>(target, "https://example.com/root")
            })
            .collect(),
    );
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsUnitResource {
    r: UnitResource,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensHoldsUnitResource {
    p: u8,
    #[serde(flatten)]
    h: HoldsUnitResource,
}

#[test]
fn a_resource_in_a_flattened_struct_reads_units_as_serde_reads_them_buffered() {
    let instances: Vec<Value> = [json!(null), json!({}), json!([]), json!(1)]
        .into_iter()
        .map(|unit: Value| json!({"p": 1, "r": {"u": unit}}))
        .collect();
    assert_agrees_and_resolves::<FlattensHoldsUnitResource>(
        &ReverseCodeGenSettings::default(),
        &instances,
    );
}

/// On `OpenAPI` 3.0, which has no `$id`, a buffered copy adds no error of its own: only the
/// type's own identifier is reported.
#[test]
fn a_buffered_copy_of_a_resource_or_anchor_adds_no_error_on_openapi_30() {
    let errors = |result: Result<GeneratedSchema, Vec<json_schema_rs::ReverseCodeGenError>>| {
        result.err().map(|errors| errors.len())
    };
    let generate = |inline_subschemas: bool| ReverseCodeGenSettings {
        dialect: Some(TargetDialect::OpenApi30),
        inline_subschemas,
        ..ReverseCodeGenSettings::default()
    };
    let expected: Vec<Option<usize>> = vec![Some(1); 6];
    let actual: Vec<Option<usize>> = [false, true]
        .into_iter()
        .flat_map(|inline: bool| {
            [
                errors(
                    SchemaGenerator::new(generate(inline))
                        .into_root_schema_for::<HoldsUnitResourceBothWays>(),
                ),
                errors(
                    SchemaGenerator::new(generate(inline))
                        .into_root_schema_for::<HoldsAnchoredBothWays>(),
                ),
                errors(
                    SchemaGenerator::new(generate(inline)).into_root_schema_for::<RootResource>(),
                ),
            ]
        })
        .collect();
    assert_eq!(expected, actual);
}

/// An anchor in the root resource with the name of an anchor inside a resource read from a
/// buffered copy.
#[derive(Deserialize, ToJsonSchema)]
#[json_schema(id = "#a")]
#[expect(dead_code)]
struct ClashB {
    n: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[json_schema(id = "#a")]
#[expect(dead_code)]
struct ClashA {
    s: String,
    u: (),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum ClashU {
    W(ClashA),
}

#[derive(Deserialize, ToJsonSchema)]
#[json_schema(id = "https://example.com/clash")]
#[expect(dead_code)]
struct ClashR {
    a: ClashA,
    x: ClashU,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum ClashI {
    V { r: ClashR },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ClashRoot {
    b: ClashB,
    i: ClashI,
}

/// The lenient copy of `ClashR` would declare `ClashA`'s anchor `a` in the root resource, which
/// `ClashB` already declares there, so the position keeps the resource's own `$ref` (read
/// strictly) and the document is valid.
#[test]
fn a_buffered_copy_that_would_redeclare_an_anchor_falls_back_to_the_resource() {
    let a = |s: Value| json!({"s": s, "u": null});
    let root = |n: Value, s: Value| json!({"b": {"n": n}, "i": {"t": "V", "r": {"a": a(s.clone()), "x": a(s)}}});
    let instances: Vec<Value> = vec![
        root(json!(1), json!("x")),
        root(json!(256), json!("x")),
        root(json!(1), json!(1)),
        json!({"b": {"n": 1}, "i": {"t": "V", "r": {"a": a(json!("x"))}}}),
    ];
    assert_agrees_and_resolves::<ClashRoot>(&ReverseCodeGenSettings::default(), &instances);
    assert!(
        !definition_names::<ClashRoot>().contains(&"ClashRBuffered".to_string()),
        "the position falls back to the resource"
    );
}

/// A hand-written type whose schema is a `$ref` to `ReferredResource`'s absolute URI; serde
/// reads it as that resource.
#[derive(Deserialize)]
#[expect(dead_code)]
struct RefersByUri {
    u: (),
}

impl ToJsonSchema for RefersByUri {
    fn json_schema() -> ReverseCodeGenResult {
        Ok(
            serde_json::from_value::<JsonSchema>(json!({"$ref": "https://example.com/ur"}))
                .expect("valid schema"),
        )
    }
}

#[derive(Deserialize, ToJsonSchema)]
#[json_schema(id = "https://example.com/ur")]
#[expect(dead_code)]
struct ReferredResource {
    u: (),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TagsReferredResource {
    V { r: ReferredResource },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsUriRef {
    k: RefersByUri,
    i: TagsReferredResource,
}

/// Every position derive builds uses the lenient copy, but the resource is still emitted with
/// its `$id`, so a hand-written `$ref` to its URI resolves.
#[test]
fn an_absolute_ref_to_a_resource_read_only_buffered_resolves() {
    let instances: Vec<Value> = [json!(null), json!({}), json!([])]
        .into_iter()
        .flat_map(|unit: Value| {
            [
                json!({"k": {"u": null}, "i": {"t": "V", "r": {"u": unit.clone()}}}),
                json!({"k": {"u": unit}, "i": {"t": "V", "r": {"u": null}}}),
            ]
        })
        .collect();
    assert_agrees_and_resolves::<HoldsUriRef>(&ReverseCodeGenSettings::default(), &instances);
}

/// A hand-written type whose schema is an error.
#[derive(Deserialize)]
struct Broken;

/// The error `Broken` returns.
fn broken_error() -> ReverseCodeGenError {
    ReverseCodeGenError::InvalidResourceId {
        schema_id: "Broken".to_string(),
        id: "broken".to_string(),
        reason: "test".to_string(),
    }
}

impl ToJsonSchema for Broken {
    fn json_schema() -> ReverseCodeGenResult {
        Err(vec![broken_error()])
    }
}

#[derive(Deserialize, ToJsonSchema)]
#[json_schema(id = "https://example.com/broken")]
#[expect(dead_code)]
struct HoldsBroken {
    b: Broken,
    u: (),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TagsHoldsBroken {
    V { r: HoldsBroken },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsBrokenBothWays {
    d: HoldsBroken,
    i: TagsHoldsBroken,
}

/// The copies built for a buffered position report no error of their own: each error is
/// reported once.
#[test]
fn a_resource_read_both_ways_reports_each_error_once() {
    let expected: Vec<Result<(), Vec<ReverseCodeGenError>>> = vec![Err(vec![broken_error()]); 4];
    let actual: Vec<Result<(), Vec<ReverseCodeGenError>>> = [false, true]
        .into_iter()
        .flat_map(|inline_subschemas: bool| {
            let settings = ReverseCodeGenSettings {
                inline_subschemas,
                ..ReverseCodeGenSettings::default()
            };
            [
                SchemaGenerator::new(settings.clone())
                    .into_root_schema_for::<HoldsBrokenBothWays>()
                    .map(|_| ()),
                SchemaGenerator::new(settings)
                    .into_root_schema_for::<TagsHoldsBroken>()
                    .map(|_| ()),
            ]
        })
        .collect();
    assert_eq!(expected, actual);
}
