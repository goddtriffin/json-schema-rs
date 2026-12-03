//! Integration test: a `#[serde(deny_unknown_fields)]` closure across `#[serde(flatten)]`
//! layers. serde rejects whatever is left in a closed struct's flatten buffer once its flattened
//! fields have read it, and a flattened field that reads the map whole (a map, a struct that
//! flattens, an internally tagged or untagged enum) takes nothing out of that buffer. A closed
//! type read that way sees every key no earlier reader took, so its closure holds for all of them.
//! The agreement tests run the same instances through serde and through the derived schema, on
//! every target, for the model (`schema()`) and the target document (`to_value()`) alike.

use json_schema_rs::{
    GeneratedSchema, ReverseCodeGenSettings, Schema, SchemaGenerator, TargetDialect, ToJsonSchema,
};
use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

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

/// Whether `schema` accepts each instance.
fn accepts(schema: &Schema, instances: &[Value]) -> Vec<bool> {
    instances
        .iter()
        .map(|instance: &Value| json_schema_rs::validate(schema, instance).is_ok())
        .collect()
}

/// The targets with `unevaluatedProperties`, which a flattened enum of several variants needs.
const UNEVALUATED_TARGETS: [TargetDialect; 3] = [
    TargetDialect::Draft201909,
    TargetDialect::Draft202012,
    TargetDialect::OpenApi31,
];

/// Asserts that, on every target, the model and the document of `T` accept each instance
/// exactly when serde reads `T` from it, and that serde gives `expected` (so the instances
/// cover both verdicts the test names).
fn assert_agrees<T: ToJsonSchema + for<'de> Deserialize<'de>>(
    instances: &[Value],
    expected: &[bool],
) {
    assert_agrees_on::<T>(&EVERY_TARGET, instances, expected);
}

/// [`assert_agrees`] on `targets` only.
fn assert_agrees_on<T: ToJsonSchema + for<'de> Deserialize<'de>>(
    targets: &[TargetDialect],
    instances: &[Value],
    expected: &[bool],
) {
    let serde: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| T::deserialize(instance).is_ok())
        .collect();
    assert_eq!(expected, serde.as_slice(), "serde's verdicts");
    for &target in targets {
        let generated: GeneratedSchema = generated::<T>(target);
        let model: Schema = Schema::from(generated.schema().clone());
        let text: String = generated.to_value().to_string();
        let document: Schema = Schema::try_from(text.as_str()).expect("parse");
        assert_eq!(serde, accepts(&model, instances), "{target:?} model");
        assert_eq!(
            serde,
            accepts(&document, instances),
            "{target:?} document: {text}"
        );
    }
}

// --- #415: a closed parent beside a struct that flattens a map ---

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Sa {
    a: u8,
}

/// Reads the map whole (it flattens), and takes nothing out of it.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Pms {
    #[serde(flatten)]
    m: BTreeMap<String, u8>,
    #[serde(flatten)]
    s: Sa,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DenyOuter {
    x: String,
    #[serde(flatten)]
    p: Pms,
}

// `Pms` takes no key, so `a` stays in the buffer and serde rejects every object.
#[test]
fn issue_415_a_closed_parent_rejects_the_keys_a_map_reading_struct_leaves() {
    assert_agrees::<DenyOuter>(
        &[
            json!({"x": "s", "a": 1}),
            json!({"x": "s", "a": 1, "z": 1}),
            json!({"x": "s"}),
        ],
        &[false, false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct MapOnly {
    #[serde(flatten)]
    m: BTreeMap<String, u8>,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DenyMapThenStruct {
    x: String,
    #[serde(flatten)]
    p: MapOnly,
    #[serde(flatten)]
    s: Sa,
}

// `Sa` takes `a`, so only a key nobody takes is left.
#[test]
fn issue_415_a_closed_parent_allows_the_keys_a_later_struct_takes() {
    assert_agrees::<DenyMapThenStruct>(
        &[
            json!({"x": "s", "a": 1}),
            json!({"x": "s", "a": 1, "z": 1}),
            json!({"x": "s", "a": 300}),
        ],
        &[true, false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DenyMap {
    x: String,
    #[serde(flatten)]
    m: BTreeMap<String, u8>,
}

// A flattened map takes nothing, so a closed parent allows only its own keys.
#[test]
fn a_closed_parent_with_a_flattened_map_allows_only_its_own_keys() {
    assert_agrees::<DenyMap>(
        &[json!({"x": "s"}), json!({"x": "s", "k": 1})],
        &[true, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OpenOuter {
    x: String,
    #[serde(flatten)]
    p: Pms,
}

// Without `deny_unknown_fields` the map judges every key left, as before.
#[test]
fn an_open_parent_lets_the_map_judge_the_keys_left() {
    assert_agrees::<OpenOuter>(
        &[
            json!({"x": "s", "a": 1}),
            json!({"x": "s", "a": 1, "z": 1}),
            json!({"x": "s", "a": 1, "z": "s"}),
        ],
        &[true, true, false],
    );
}

// The checks below leave out keys no field names: without `deny_unknown_fields` serde ignores
// them, and a derived struct without a catch-all map rejects them (`additionalProperties: false`).

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DenyPms {
    #[serde(flatten)]
    m: BTreeMap<String, u8>,
    #[serde(flatten)]
    s: Sa,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OuterDenyPms {
    x: String,
    #[serde(flatten)]
    p: DenyPms,
}

// The closed struct reads the map whole: it sees only what its parent did not take.
#[test]
fn a_flattened_closed_struct_with_a_map_rejects_the_keys_its_parent_does_not_take() {
    assert_agrees::<OuterDenyPms>(
        &[
            json!({"x": "s", "a": 1}),
            json!({"x": "s", "a": 1, "z": 1}),
            json!({"x": "s", "a": 300}),
        ],
        &[true, false, false],
    );
}

// --- #409: a flattened closed struct that flattens ---

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct PlainB {
    b: i64,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct D {
    a: i64,
    #[serde(flatten)]
    pb: PlainB,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct SecondX {
    x: i64,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ClosedFirst {
    #[serde(flatten)]
    d: D,
    #[serde(flatten)]
    s: SecondX,
}

// `D` reads the map whole before `SecondX` takes `x`, so it sees `x` and rejects it.
#[test]
fn issue_409_a_closed_struct_that_flattens_rejects_a_later_fields_key() {
    assert_agrees::<ClosedFirst>(
        &[json!({"a": 1, "b": 1, "x": 1}), json!({"a": 1, "b": 1})],
        &[false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ClosedLast {
    #[serde(flatten)]
    s: SecondX,
    #[serde(flatten)]
    d: D,
}

// After `SecondX` took `x`, `D` sees only its own keys, and still rejects any other.
#[test]
fn issue_409_a_closed_struct_that_flattens_allows_an_earlier_fields_key() {
    assert_agrees::<ClosedLast>(
        &[
            json!({"a": 1, "b": 1, "x": 1}),
            json!({"a": 1, "b": 1, "x": 1, "z": 1}),
            json!({"a": 1, "x": 1}),
        ],
        &[true, false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OpenD {
    a: i64,
    #[serde(flatten)]
    pb: PlainB,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OpenFirst {
    #[serde(flatten)]
    d: OpenD,
    #[serde(flatten)]
    s: SecondX,
}

// Without `deny_unknown_fields` the struct ignores what it does not read, as before.
#[test]
fn an_open_struct_that_flattens_ignores_a_later_fields_key() {
    assert_agrees::<OpenFirst>(
        &[json!({"a": 1, "b": 1, "x": 1}), json!({"a": 1, "b": 1})],
        &[true, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionalClosed {
    x: i64,
    #[serde(flatten)]
    d: Option<D>,
}

// serde reads `None` when the closed struct rejects a key, so the closure rejects nothing.
#[test]
fn an_optional_closed_struct_that_flattens_rejects_nothing() {
    assert_agrees::<OptionalClosed>(
        &[
            json!({"x": 1, "a": 1, "b": 1}),
            json!({"x": 1}),
            json!({"x": "s"}),
        ],
        &[true, true, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsEmpty {
    x: i64,
    #[serde(flatten)]
    e: Empty,
}

// A closed struct with no flattened field takes its keys, and sees no other.
#[test]
fn a_flattened_closed_struct_without_flattens_rejects_nothing_beside_it() {
    assert_agrees::<HoldsEmpty>(&[json!({"x": 1}), json!({})], &[true, false]);
}

// --- #408: an internally tagged newtype variant whose payload is closed ---

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct PayloadA {
    a: i64,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum E {
    V(PayloadA),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct EnumFirst {
    #[serde(flatten)]
    e: E,
    #[serde(flatten)]
    s: SecondX,
}

// The payload reads the buffered map whole but the tag, `x` included, and rejects it.
#[test]
fn issue_408_a_closed_payload_rejects_a_later_fields_key() {
    assert_agrees::<EnumFirst>(
        &[json!({"t": "V", "a": 1, "x": 1}), json!({"t": "V", "a": 1})],
        &[false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct EnumLast {
    #[serde(flatten)]
    s: SecondX,
    #[serde(flatten)]
    e: E,
}

#[test]
fn issue_408_a_closed_payload_allows_an_earlier_fields_key() {
    assert_agrees::<EnumLast>(
        &[
            json!({"t": "V", "a": 1, "x": 1}),
            json!({"t": "V", "a": 1, "x": 1, "z": 1}),
            json!({"t": "V", "x": 1}),
        ],
        &[true, false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OpenPayload {
    a: i64,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum OpenE {
    V(OpenPayload),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OpenEnumFirst {
    #[serde(flatten)]
    e: OpenE,
    #[serde(flatten)]
    s: SecondX,
}

#[test]
fn an_open_payload_ignores_a_later_fields_key() {
    assert_agrees::<OpenEnumFirst>(
        &[json!({"t": "V", "a": 1, "x": 1}), json!({"t": "V", "x": 1})],
        &[true, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t", deny_unknown_fields)]
#[expect(dead_code)]
enum ClosedStructVariant {
    V { a: i64 },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct StructVariantFirst {
    #[serde(flatten)]
    e: ClosedStructVariant,
    #[serde(flatten)]
    s: SecondX,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct StructVariantLast {
    #[serde(flatten)]
    s: SecondX,
    #[serde(flatten)]
    e: ClosedStructVariant,
}

// A struct variant of a closed enum rejects what it does not read, like a closed payload.
#[test]
fn a_closed_struct_variant_rejects_a_later_fields_key() {
    assert_agrees::<StructVariantFirst>(
        &[json!({"t": "V", "a": 1, "x": 1}), json!({"t": "V", "a": 1})],
        &[false, false],
    );
    assert_agrees::<StructVariantLast>(
        &[
            json!({"t": "V", "a": 1, "x": 1}),
            json!({"t": "V", "a": 1, "x": 1, "z": 1}),
        ],
        &[true, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DenyWithEnum {
    x: i64,
    #[serde(flatten)]
    e: E,
}

// The enum reads a copy and takes nothing, so its keys stay in the closed parent's buffer.
#[test]
fn a_closed_parent_rejects_the_keys_an_internally_tagged_enum_leaves() {
    assert_agrees::<DenyWithEnum>(
        &[json!({"x": 1, "t": "V", "a": 1}), json!({"x": 1})],
        &[false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct PayloadB {
    b: i64,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TwoClosed {
    V(PayloadA),
    W(PayloadB),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TwoClosedFirst {
    #[serde(flatten)]
    e: TwoClosed,
    #[serde(flatten)]
    s: SecondX,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TwoClosedLast {
    #[serde(flatten)]
    s: SecondX,
    #[serde(flatten)]
    e: TwoClosed,
}

// With two variants the enum is an `allOf` part, whose closed branches judge the same keys.
#[test]
fn closed_payloads_of_two_variants_reject_a_later_fields_key() {
    assert_agrees_on::<TwoClosedFirst>(
        &UNEVALUATED_TARGETS,
        &[
            json!({"t": "V", "a": 1, "x": 1}),
            json!({"t": "W", "b": 1, "x": 1}),
        ],
        &[false, false],
    );
    assert_agrees_on::<TwoClosedLast>(
        &UNEVALUATED_TARGETS,
        &[
            json!({"t": "V", "a": 1, "x": 1}),
            json!({"t": "W", "b": 1, "x": 1}),
            json!({"t": "W", "b": 1, "x": 1, "z": 1}),
        ],
        &[true, true, false],
    );
}
