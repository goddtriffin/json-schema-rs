//! Integration test: what serde lets a `#[serde(flatten)]` field get away with, and the schema
//! must too. A flattened field that reads the map whole (a struct that flattens, an internally
//! tagged or untagged enum) ignores the keys it does not read unless it is
//! `#[serde(deny_unknown_fields)]`, so a later flattened field still reads them; an `Option`
//! field reads `None` when its type fails; a `#[serde(other)]` variant reads any unknown tag;
//! and an aliased field reads from any one of its names. The agreement tests run the same
//! instances through serde and through the derived schema, on every target that can express the
//! schema, for the model (`schema()`) and the target document (`to_value()`) alike.

use json_schema_rs::{
    GeneratedSchema, ReverseCodeGenError, ReverseCodeGenSettings, Schema, SchemaGenerator,
    TargetDialect, ToJsonSchema,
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

/// The targets with `unevaluatedProperties`, which a flattened part that is not a plain object
/// needs.
const UNEVALUATED_TARGETS: [TargetDialect; 3] = [
    TargetDialect::Draft201909,
    TargetDialect::Draft202012,
    TargetDialect::OpenApi31,
];

/// The targets without `unevaluatedProperties`.
const DRAFTS_4_TO_7: [TargetDialect; 3] = [
    TargetDialect::Draft04,
    TargetDialect::Draft06,
    TargetDialect::Draft07,
];

/// The document `T` generates for `target`.
fn generated<T: ToJsonSchema>(
    target: TargetDialect,
) -> Result<GeneratedSchema, Vec<ReverseCodeGenError>> {
    SchemaGenerator::new(ReverseCodeGenSettings {
        dialect: Some(target),
        ..ReverseCodeGenSettings::default()
    })
    .into_root_schema_for::<T>()
}

/// Whether `schema` accepts each instance.
fn accepts(schema: &Schema, instances: &[Value]) -> Vec<bool> {
    instances
        .iter()
        .map(|instance: &Value| json_schema_rs::validate(schema, instance).is_ok())
        .collect()
}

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
        let generated: GeneratedSchema = generated::<T>(target).expect("schema");
        let model: Schema = Schema::from(generated.schema().clone());
        let text: String = generated.to_value().to_string();
        let document: Schema = Schema::try_from(text.as_str()).expect("parse");
        assert_eq!(
            serde,
            accepts(&model, instances),
            "{target:?} model: {text}"
        );
        assert_eq!(
            serde,
            accepts(&document, instances),
            "{target:?} document: {text}"
        );
    }
}

/// [`assert_agrees_on`] the targets with `unevaluatedProperties`, and asserts that drafts 4-7,
/// which cannot express the schema, report `unevaluatedProperties` at the root.
fn assert_agrees_where_expressible<T: ToJsonSchema + for<'de> Deserialize<'de>>(
    instances: &[Value],
    expected: &[bool],
) {
    assert_agrees_on::<T>(&UNEVALUATED_TARGETS, instances, expected);
    for target in DRAFTS_4_TO_7 {
        let errors: Vec<ReverseCodeGenError> = generated::<T>(target).expect_err("unrepresentable");
        assert!(
            errors.iter().all(|error: &ReverseCodeGenError| matches!(
                error,
                ReverseCodeGenError::UnrepresentableKeyword { keyword, .. }
                    if keyword == "unevaluatedProperties"
            )),
            "{target:?}: {errors:?}"
        );
    }
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct SecondX {
    x: i64,
}

// --- #406: a flattened whole-map part rejects keys a later flattened field reads ---

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum ExternalKOrJ {
    K(i64),
    J(i64),
}

/// Reads the map whole: it flattens an externally tagged enum.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlatteningKOrJ {
    #[serde(flatten)]
    e: ExternalKOrJ,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct StructThenX {
    #[serde(flatten)]
    inner: FlatteningKOrJ,
    #[serde(flatten)]
    s: SecondX,
}

#[test]
fn issue_406_a_struct_that_flattens_an_enum_leaves_a_later_fields_key() {
    assert_agrees_where_expressible::<StructThenX>(
        &[
            json!({"J": 1, "x": 1}),
            json!({"K": 1, "x": 1}),
            json!({"J": 1}),
            json!({"J": "s", "x": 1}),
        ],
        &[true, true, false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum InternalVW {
    V { a: i64 },
    W { b: i64 },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct InternalThenX {
    #[serde(flatten)]
    e: InternalVW,
    #[serde(flatten)]
    s: SecondX,
}

#[test]
fn issue_406_an_internally_tagged_enum_leaves_a_later_fields_key() {
    assert_agrees_where_expressible::<InternalThenX>(
        &[
            json!({"t": "V", "a": 1, "x": 1}),
            json!({"t": "W", "b": 1, "x": 1}),
            json!({"t": "V", "a": 1}),
            json!({"t": "V", "b": 1, "x": 1}),
            json!({"t": "U", "a": 1, "x": 1}),
        ],
        &[true, true, false, false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum UntaggedAB {
    A { a: i64 },
    B { b: i64 },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct UntaggedThenX {
    #[serde(flatten)]
    e: UntaggedAB,
    #[serde(flatten)]
    s: SecondX,
}

#[test]
fn issue_406_an_untagged_enum_leaves_a_later_fields_key() {
    assert_agrees_where_expressible::<UntaggedThenX>(
        &[
            json!({"b": 1, "x": 1}),
            json!({"a": 1, "x": 1}),
            json!({"a": 1, "b": 1, "x": 1}),
            json!({"b": 1}),
            json!({"c": 1, "x": 1}),
            json!({"b": "s", "x": 1}),
        ],
        &[true, true, true, false, false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum UntaggedNewtypes {
    A(Sa),
    B(Sb),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Sa {
    a: i64,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Sb {
    b: i64,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct UntaggedNewtypesThenX {
    #[serde(flatten)]
    e: UntaggedNewtypes,
    #[serde(flatten)]
    s: SecondX,
}

// A newtype payload ignores the keys it does not read unless it denies them.
#[test]
fn an_untagged_newtype_payload_leaves_a_later_fields_key() {
    assert_agrees_where_expressible::<UntaggedNewtypesThenX>(
        &[
            json!({"b": 1, "x": 1}),
            json!({"a": 1, "x": 1}),
            json!({"b": 1}),
            json!({"c": 1, "x": 1}),
        ],
        &[true, true, false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum InternalNewtypes {
    A(Sa),
    B(Sb),
    U,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct InternalNewtypesThenX {
    #[serde(flatten)]
    e: InternalNewtypes,
    #[serde(flatten)]
    s: SecondX,
}

#[test]
fn internally_tagged_newtype_and_unit_variants_leave_a_later_fields_key() {
    assert_agrees_where_expressible::<InternalNewtypesThenX>(
        &[
            json!({"t": "B", "b": 1, "x": 1}),
            json!({"t": "U", "x": 1}),
            json!({"t": "A", "b": 1, "x": 1}),
            json!({"t": "U"}),
        ],
        &[true, true, false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged, deny_unknown_fields)]
#[expect(dead_code)]
enum ClosedUntaggedAB {
    A { a: i64 },
    B { b: i64 },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ClosedUntaggedThenX {
    #[serde(flatten)]
    e: ClosedUntaggedAB,
    #[serde(flatten)]
    s: SecondX,
}

// With `deny_unknown_fields` the enum still rejects every key it does not read.
#[test]
fn a_closed_untagged_enum_still_rejects_a_later_fields_key() {
    assert_agrees_where_expressible::<ClosedUntaggedThenX>(
        &[json!({"b": 1, "x": 1}), json!({"a": 1, "x": 1})],
        &[false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct ClosedFlatteningKOrJ {
    #[serde(flatten)]
    e: ExternalKOrJ,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ClosedStructThenX {
    #[serde(flatten)]
    inner: ClosedFlatteningKOrJ,
    #[serde(flatten)]
    s: SecondX,
}

#[test]
fn a_closed_struct_that_flattens_an_enum_still_rejects_a_later_fields_key() {
    assert_agrees_where_expressible::<ClosedStructThenX>(
        &[json!({"J": 1, "x": 1}), json!({"J": 1})],
        &[false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct XThenUntagged {
    #[serde(flatten)]
    s: SecondX,
    #[serde(flatten)]
    e: UntaggedAB,
}

// An earlier field's key was never a problem.
#[test]
fn an_untagged_enum_after_a_struct_agrees() {
    assert_agrees_where_expressible::<XThenUntagged>(
        &[
            json!({"b": 1, "x": 1}),
            json!({"x": 1}),
            json!({"a": "s", "x": 1}),
        ],
        &[true, false, false],
    );
}

// --- #414: a flattened Option part constrains its keys' types ---

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum NewtypeK {
    K(String),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct MapThenOptionalK {
    #[serde(flatten)]
    m: BTreeMap<String, u8>,
    #[serde(flatten)]
    e: Option<NewtypeK>,
}

// `K` fails to read `1` as a string, so `e` is `None` and the map reads `K` as `1u8`.
#[test]
fn issue_414_an_optional_enum_does_not_type_its_keys() {
    assert_agrees::<MapThenOptionalK>(
        &[
            json!({"K": 1}),
            json!({"K": "s"}),
            json!({"K": 300}),
            json!({}),
        ],
        &[true, false, false, true],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct SaString {
    a: String,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionalStruct {
    x: String,
    #[serde(flatten)]
    s: Option<SaString>,
}

#[test]
fn issue_414_an_optional_struct_does_not_type_its_keys() {
    assert_agrees::<OptionalStruct>(
        &[
            json!({"x": "s", "a": 1}),
            json!({"x": "s", "a": "s"}),
            json!({"x": "s"}),
            json!({"x": 1, "a": "s"}),
        ],
        &[true, true, true, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionalMap {
    x: String,
    #[serde(flatten)]
    m: Option<BTreeMap<String, u8>>,
}

#[test]
fn issue_414_an_optional_map_does_not_type_the_keys_left() {
    assert_agrees::<OptionalMap>(
        &[
            json!({"x": "s", "y": "s"}),
            json!({"x": "s", "y": 1}),
            json!({"x": "s"}),
            json!({"y": 1}),
        ],
        &[true, true, true, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionalPms {
    x: String,
    #[serde(flatten)]
    p: Option<Pms>,
}

// The struct's map check goes with it: serde gives `None` when the map rejects a key.
#[test]
fn issue_414_an_optional_struct_with_a_map_does_not_type_its_keys() {
    assert_agrees::<OptionalPms>(
        &[
            json!({"x": "s", "a": 1, "y": "s"}),
            json!({"x": "s", "a": "s"}),
            json!({"x": "s"}),
            json!({"a": 1}),
        ],
        &[true, true, true, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Ac {
    a: u8,
    c: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DenyingOptionalAc {
    b: u8,
    #[serde(flatten)]
    o: Option<Ac>,
}

// serde takes `a`, fails on it and gives `None`, leaving `c` in the buffer, which the
// `deny_unknown_fields` parent rejects; the schema keeps the field's types.
#[test]
fn issue_414_a_denying_parent_judges_the_keys_an_optional_struct_leaves() {
    assert_agrees::<DenyingOptionalAc>(
        &[
            json!({"a": "x", "b": 1, "c": 1}),
            json!({"a": 1, "b": 1, "c": 1}),
            json!({"b": 1}),
            json!({"b": 1, "c": 1}),
            json!({"b": 1, "zz": 1}),
        ],
        &[false, true, true, true, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Ac2 {
    a: u8,
    c: String,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionalAcThenMap {
    #[serde(flatten)]
    o: Option<Ac2>,
    #[serde(flatten)]
    m: BTreeMap<String, u8>,
}

// serde takes `a`, fails on it and gives `None`, leaving `c` to the map, which rejects `"s"`;
// the schema keeps the field's types.
#[test]
fn issue_414_a_later_map_judges_the_keys_an_optional_struct_leaves() {
    assert_agrees::<OptionalAcThenMap>(
        &[
            json!({"a": "x", "c": "s"}),
            json!({"a": 1, "c": "s"}),
            json!({"z": 1}),
            json!({"z": "s"}),
        ],
        &[false, true, true, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionalAcThenX {
    #[serde(flatten)]
    o: Option<Ac>,
    #[serde(flatten)]
    s: SecondX,
}

// A later field taking only other keys never sees the keys the `Option` leaves.
#[test]
fn issue_414_a_later_field_taking_other_keys_leaves_an_optional_struct_untyped() {
    assert_agrees::<OptionalAcThenX>(
        &[
            json!({"a": "x", "c": 1, "x": 1}),
            json!({"a": 1, "c": "s", "x": 1}),
            json!({"a": 1, "c": 1, "x": 1}),
            json!({"a": 1, "c": 1}),
        ],
        &[true, true, true, false],
    );
}

// --- #416: an alias inside a flattened map-plus-struct ---

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct SaAlias {
    #[serde(alias = "b")]
    a: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct PmsAlias {
    #[serde(flatten)]
    m: BTreeMap<String, u8>,
    #[serde(flatten)]
    s: SaAlias,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OuterAlias {
    x: String,
    #[serde(flatten)]
    p: PmsAlias,
}

#[test]
fn issue_416_an_alias_inside_a_flattened_map_and_struct_agrees_on_every_draft() {
    assert_agrees::<OuterAlias>(
        &[
            json!({"x": "s", "a": 1}),
            json!({"x": "s", "b": 1}),
            json!({"x": "s", "a": 1, "b": 1}),
            json!({"x": "s"}),
            json!({"x": "s", "b": 1, "z": 2}),
            json!({"x": "s", "b": 1, "z": "s"}),
            json!({"x": "s", "b": 300}),
        ],
        &[true, true, false, false, true, false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Pms {
    #[serde(flatten)]
    m: BTreeMap<String, u8>,
    #[serde(flatten)]
    s: Sa,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OuterTakingB {
    b: String,
    #[serde(flatten)]
    p: PmsAlias,
}

// The parent takes `b`, so the struct reads `a` only, and the map never sees `b`.
#[test]
fn an_alias_the_parent_takes_moves_up_without_it() {
    assert_agrees::<OuterTakingB>(
        &[
            json!({"b": "s", "a": 1}),
            json!({"b": "s"}),
            json!({"b": "s", "a": 1, "z": 1}),
        ],
        &[true, false, true],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct SaOptionalAlias {
    #[serde(alias = "b")]
    a: Option<u8>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct PmsOptionalAlias {
    #[serde(flatten)]
    m: BTreeMap<String, u8>,
    #[serde(flatten)]
    s: SaOptionalAlias,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OuterOptionalAlias {
    x: String,
    #[serde(flatten)]
    p: PmsOptionalAlias,
}

#[test]
fn an_optional_alias_inside_a_flattened_map_and_struct_agrees_on_every_draft() {
    assert_agrees::<OuterOptionalAlias>(
        &[
            json!({"x": "s", "b": 1}),
            json!({"x": "s"}),
            json!({"x": "s", "a": 1, "b": 1}),
        ],
        &[true, true, false],
    );
}

// --- #509: a flattened internally tagged enum with a #[serde(other)] variant ---

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "kind", deny_unknown_fields)]
#[expect(dead_code)]
enum Oth {
    A {
        a: u8,
    },
    #[serde(other)]
    O,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OtherThenX {
    #[serde(flatten)]
    oth: Oth,
    #[serde(flatten)]
    sx: SecondX,
}

// `zz` falls through to `O`, a unit variant, which ignores every other key; `A` denies them.
#[test]
fn issue_509_an_other_variant_accepts_an_unknown_tag() {
    assert_agrees_where_expressible::<OtherThenX>(
        &[
            json!({"kind": "zz", "x": 1}),
            json!({"kind": "O", "x": 1}),
            json!({"kind": "A", "a": 1, "x": 1}),
            json!({"kind": "zz"}),
        ],
        &[true, true, false, false],
    );
}

// --- #406: only a flattened view leaves unknown keys ---

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct XFlatteningKOrJ {
    x: i64,
    #[serde(flatten)]
    e: ExternalKOrJ,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TaggedXFlattening {
    A(XFlatteningKOrJ),
}

// Not flattened, the struct and the enum carrying it stay closed by policy.
#[test]
fn a_struct_that_flattens_stays_closed_where_it_is_not_flattened() {
    for target in UNEVALUATED_TARGETS {
        for (accepted, rejected, schema) in [
            (
                json!({"x": 1, "K": 1}),
                json!({"x": 1, "K": 1, "zz": 1}),
                generated::<XFlatteningKOrJ>(target).expect("schema"),
            ),
            (
                json!({"t": "A", "x": 1, "K": 1}),
                json!({"t": "A", "x": 1, "K": 1, "zz": 1}),
                generated::<TaggedXFlattening>(target).expect("schema"),
            ),
        ] {
            let text: String = schema.to_value().to_string();
            let document: Schema = Schema::try_from(text.as_str()).expect("parse");
            let model: Schema = Schema::from(schema.schema().clone());
            for schema in [&model, &document] {
                assert_eq!(
                    vec![true, false],
                    accepts(schema, &[accepted.clone(), rejected.clone()]),
                    "{target:?}: {text}"
                );
            }
        }
    }
}
