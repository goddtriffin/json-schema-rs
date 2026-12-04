//! Integration test: what serde lets a `#[serde(flatten)]` field get away with, and the schema
//! must too. A flattened field that reads the map whole (a struct that flattens, an internally
//! tagged or untagged enum) ignores the keys it does not read unless it is
//! `#[serde(deny_unknown_fields)]`, so a later flattened field still reads them; an `Option`
//! field reads `None` when its type fails; a `#[serde(other)]` variant reads any unknown tag;
//! and an aliased field reads from any one of its names. The agreement tests run the same
//! instances through serde and through the derived schema, on every target that can express the
//! schema, for the model (`schema()`) and the target document (`to_value()`) alike.

use json_schema_rs::{
    GeneratedSchema, Nullable, ReverseCodeGenError, ReverseCodeGenSettings, Schema,
    SchemaGenerator, TargetDialect, ToJsonSchema,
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

/// One instance per tag: `kind` set to it, beside the entries of `rest`.
fn with_tags(tags: &[Value], rest: &Value) -> Vec<Value> {
    tags.iter()
        .map(|tag: &Value| {
            let mut instance: Value = rest.clone();
            instance["kind"] = tag.clone();
            instance
        })
        .collect()
}

/// A tag of every JSON type; with the variants of [`Oth`], the index of `A`, then indexes past it.
fn tags_of_every_type() -> Vec<Value> {
    vec![
        json!("zz"),
        json!(0),
        json!(1),
        json!(7),
        json!(u64::MAX),
        json!(-1),
        json!(1.5),
        json!(1e30),
        json!(true),
        json!(null),
        json!([]),
        json!([1]),
        json!({}),
        json!({"A": 1}),
    ]
}

/// serde's verdicts on [`tags_of_every_type`] where it reads the tag from a buffered copy: an
/// unsigned integer is a variant's index, and one no named variant has reaches `O`. (Index 0 is
/// `A`, whose `a` is missing.)
const BUFFERED_TAG_VERDICTS: [bool; 14] = [
    true, false, true, true, true, false, false, false, false, false, false, false, false, false,
];

/// serde's verdicts on [`tags_of_every_type`] where it reads the tag from the format itself.
const DIRECT_TAG_VERDICTS: [bool; 14] = [
    true, false, false, false, false, false, false, false, false, false, false, false, false, false,
];

#[test]
fn a_flattened_other_variant_accepts_the_tags_of_every_type_serde_reads() {
    assert_agrees_where_expressible::<OtherThenX>(
        &with_tags(&tags_of_every_type(), &json!({"x": 1})),
        &BUFFERED_TAG_VERDICTS,
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "outer")]
#[expect(dead_code)]
enum CarriesOther {
    V(Oth),
}

// An internally tagged newtype's payload is read from a buffered copy too.
#[test]
fn an_other_variant_inside_an_internally_tagged_newtype_accepts_the_tags_serde_reads() {
    assert_agrees::<CarriesOther>(
        &with_tags(&tags_of_every_type(), &json!({"outer": "V"})),
        &BUFFERED_TAG_VERDICTS,
    );
}

#[test]
fn an_other_variant_that_is_not_flattened_accepts_string_tags_only() {
    assert_agrees::<Oth>(
        &with_tags(&tags_of_every_type(), &json!({})),
        &DIRECT_TAG_VERDICTS,
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "kind", content = "c")]
#[expect(dead_code)]
enum AdjacentOther {
    A {
        a: u8,
    },
    #[serde(other)]
    O,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct AdjacentOtherBesideX {
    x: i64,
    #[serde(flatten)]
    adjacent: AdjacentOther,
}

#[test]
fn an_adjacently_tagged_other_variant_accepts_string_tags_only() {
    assert_agrees::<AdjacentOther>(
        &with_tags(&tags_of_every_type(), &json!({})),
        &DIRECT_TAG_VERDICTS,
    );
}

#[test]
fn a_flattened_adjacently_tagged_other_variant_accepts_string_tags_only() {
    assert_agrees_where_expressible::<AdjacentOtherBesideX>(
        &with_tags(&tags_of_every_type(), &json!({"x": 1})),
        &DIRECT_TAG_VERDICTS,
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum ExternalOther {
    A,
    #[serde(alias = "c")]
    B(u8),
    #[serde(skip_deserializing)]
    Skipped,
    #[serde(other)]
    O,
}

// serde reads the name of a variant with a payload as that variant, which a string does not give.
#[test]
fn an_externally_tagged_other_variant_accepts_every_name_no_variant_has() {
    assert_agrees::<ExternalOther>(
        &[
            json!("A"),
            json!("O"),
            json!("zz"),
            json!("Skipped"),
            json!({"B": 1}),
            json!("B"),
            json!("c"),
            json!(1),
            json!({"zz": 1}),
        ],
        &[true, true, true, true, true, false, false, false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ExternalOtherBesideX {
    x: i64,
    #[serde(flatten)]
    external: ExternalOther,
}

#[test]
fn a_flattened_externally_tagged_other_variant_rejects_an_unknown_name() {
    assert_agrees_where_expressible::<ExternalOtherBesideX>(
        &[json!({"x": 1, "B": 1}), json!({"x": 1, "zz": null})],
        &[true, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "kind")]
#[expect(dead_code)]
enum IndexedOther {
    #[serde(skip_deserializing)]
    Skipped,
    #[serde(alias = "b", alias = "c")]
    A {
        a: u8,
    },
    B {
        b: u8,
    },
    #[serde(other)]
    O,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "outer")]
#[expect(dead_code)]
enum CarriesIndexedOther {
    V(IndexedOther),
}

// serde numbers the variants it reads: a skipped one has no index, an alias none of its own.
#[test]
fn a_skipped_variant_and_an_alias_take_no_index() {
    assert_agrees::<CarriesIndexedOther>(
        &with_tags(
            &[json!(0), json!(1), json!(2), json!("Skipped"), json!("c")],
            &json!({"outer": "V"}),
        ),
        &[false, false, true, true, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "kind")]
enum OnlyOther {
    #[serde(other)]
    O,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "outer")]
enum CarriesOnlyOther {
    V(OnlyOther),
}

#[test]
fn an_enum_of_only_an_other_variant_accepts_every_index() {
    assert_agrees::<CarriesOnlyOther>(
        &with_tags(&[json!(0), json!(1), json!(-1)], &json!({"outer": "V"})),
        &[true, true, false],
    );
}

// OpenAPI 3.0 has no type arrays, and the validator does not read its documents.
#[test]
fn the_tag_of_a_flattened_other_variant_is_an_any_of_in_openapi_30() {
    let expected: Value = json!({
        "type": "object",
        "properties": {
            "outer": { "type": "string", "enum": ["V"] },
            "kind": {
                "anyOf": [
                    { "type": "integer", "minimum": 0, "maximum": u64::MAX },
                    { "type": "string", "minimum": 0, "maximum": u64::MAX }
                ]
            }
        },
        "required": ["outer", "kind"]
    });
    let actual: Value = generated::<CarriesOnlyOther>(TargetDialect::OpenApi30)
        .expect("schema")
        .to_value();
    assert_eq!(expected, actual);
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

// --- A newtype is read as its field wherever it stands, so it has the field's schema there ---

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NewtypeOther(Oth);

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NewtypeOfNewtypeOther(Box<NewtypeOther>);

/// Documented, so the schema carries an annotation.
#[derive(Deserialize, ToJsonSchema)]
#[serde(transparent)]
#[expect(dead_code)]
struct TransparentOther {
    other: Oth,
}

#[derive(Deserialize, ToJsonSchema)]
#[json_schema(id = "https://example.com/other")]
#[expect(dead_code)]
struct ResourceOther(Oth);

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NewtypeOptionOther(Option<Oth>);

/// `x` and a flattened field, then an internally tagged newtype payload, of the type `$ty`.
macro_rules! uses_of {
    ($flattens:ident, $carries:ident, $ty:ty) => {
        #[derive(Deserialize, ToJsonSchema)]
        #[expect(dead_code)]
        struct $flattens {
            x: i64,
            #[serde(flatten)]
            inner: $ty,
        }

        #[derive(Deserialize, ToJsonSchema)]
        #[serde(tag = "outer")]
        #[expect(dead_code)]
        enum $carries {
            V($ty),
        }
    };
}

uses_of!(FlattensNewtype, CarriesNewtype, NewtypeOther);
uses_of!(
    FlattensNewtypeOfNewtype,
    CarriesNewtypeOfNewtype,
    NewtypeOfNewtypeOther
);
uses_of!(FlattensTransparent, CarriesTransparent, TransparentOther);
uses_of!(FlattensResource, CarriesResource, ResourceOther);

#[test]
fn a_flattened_newtype_accepts_what_its_field_accepts() {
    let instances: Vec<Value> = with_tags(&tags_of_every_type(), &json!({"x": 1}));
    assert_agrees_where_expressible::<FlattensNewtype>(&instances, &BUFFERED_TAG_VERDICTS);
    assert_agrees_where_expressible::<FlattensNewtypeOfNewtype>(&instances, &BUFFERED_TAG_VERDICTS);
    assert_agrees_where_expressible::<FlattensTransparent>(&instances, &BUFFERED_TAG_VERDICTS);
    assert_agrees_where_expressible::<FlattensResource>(&instances, &BUFFERED_TAG_VERDICTS);

    let fields: [Value; 3] = [
        json!({"kind": "A", "a": 1, "x": 1}),
        json!({"kind": "A", "x": 1}),
        json!({"kind": "A", "a": 1}),
    ];
    assert_agrees_where_expressible::<FlattensNewtype>(&fields, &[true, false, false]);
    assert_agrees_where_expressible::<FlattensTransparent>(&fields, &[true, false, false]);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "outer")]
#[expect(dead_code)]
enum CarriesOptionOther {
    V(Option<Oth>),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "outer")]
#[expect(dead_code)]
enum CarriesNewtypeOption {
    V(NewtypeOptionOther),
}

// serde reads an `Option` payload from the rest of the object, which is never `null`.
#[test]
fn an_internally_tagged_payload_accepts_what_its_wrapped_type_accepts() {
    let instances: Vec<Value> = with_tags(&tags_of_every_type(), &json!({"outer": "V"}));
    assert_agrees::<CarriesNewtype>(&instances, &BUFFERED_TAG_VERDICTS);
    assert_agrees::<CarriesNewtypeOfNewtype>(&instances, &BUFFERED_TAG_VERDICTS);
    assert_agrees::<CarriesTransparent>(&instances, &BUFFERED_TAG_VERDICTS);
    assert_agrees::<CarriesResource>(&instances, &BUFFERED_TAG_VERDICTS);
    assert_agrees::<CarriesOptionOther>(&instances, &BUFFERED_TAG_VERDICTS);
    assert_agrees::<CarriesNewtypeOption>(&instances, &BUFFERED_TAG_VERDICTS);
}

/// Documented, so the schema carries an annotation.
#[derive(Deserialize, ToJsonSchema)]
#[serde(transparent)]
#[expect(dead_code)]
struct TransparentUnit {
    unit: (),
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "outer")]
#[expect(dead_code)]
enum CarriesUnits {
    Unit(()),
    Optional(Option<()>),
    Documented(TransparentUnit),
}

#[test]
fn an_internally_tagged_unit_payload_accepts_no_key_but_the_tag() {
    assert_agrees::<CarriesUnits>(
        &[
            json!({"outer": "Unit"}),
            json!({"outer": "Optional"}),
            json!({"outer": "Documented"}),
            json!({"outer": "Unit", "x": 1}),
            json!({"outer": "Optional", "x": 1}),
            json!({"outer": "Documented", "x": 1}),
        ],
        &[true, true, true, false, false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "kind")]
#[expect(dead_code)]
enum Tree {
    Node { child: Box<NewtypeTree> },
    Leaf { v: u8 },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NewtypeTree(Tree);

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensTree {
    x: i64,
    #[serde(flatten)]
    tree: NewtypeTree,
}

#[test]
fn a_flattened_recursive_newtype_accepts_every_depth() {
    assert_agrees_where_expressible::<FlattensTree>(
        &[
            json!({"x": 1, "kind": "Leaf", "v": 1}),
            json!({"x": 1, "kind": "Node", "child": {"kind": "Leaf", "v": 1}}),
            json!({"x": 1, "kind": "Node", "child": {"kind": "Node", "child": {"kind": "Leaf", "v": 1}}}),
            json!({"x": 1, "kind": "Node", "child": {"kind": "Leaf"}}),
            json!({"x": 1, "kind": "Node"}),
        ],
        &[true, true, true, false, false],
    );
}

/// Holds itself, so no value of it exists; its schema must still end.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsItself(Option<Box<HoldsItself>>);

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensHoldsItself {
    #[serde(flatten)]
    inner: HoldsItself,
}

#[test]
fn a_flattened_newtype_that_holds_itself_has_a_schema() {
    for target in UNEVALUATED_TARGETS {
        let actual: Result<GeneratedSchema, Vec<ReverseCodeGenError>> =
            generated::<FlattensHoldsItself>(target);
        assert!(actual.is_ok(), "{target:?}: {actual:?}");
    }
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OneField {
    a: u8,
}

/// Documented, so the schema carries an annotation.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct DocumentedOneField(OneField);

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensDocumentedOneField {
    x: i64,
    #[serde(flatten)]
    inner: DocumentedOneField,
}

// Merged into the parent like the struct itself, so every target can express it.
#[test]
fn a_flattened_newtype_of_a_struct_merges_into_its_parent() {
    assert_agrees::<FlattensDocumentedOneField>(
        &[
            json!({"x": 1, "a": 1}),
            json!({"x": 1}),
            json!({"x": 1, "a": "s"}),
        ],
        &[true, false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NewtypeOptionExternal(Option<ExternalKOrJ>);

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DeniesBesideNewtypeOptionExternal {
    x: u8,
    #[serde(flatten)]
    inner: NewtypeOptionExternal,
}

#[test]
fn a_denying_parent_of_a_newtype_over_an_optional_external_enum_agrees_where_expressible() {
    assert_agrees_where_expressible::<DeniesBesideNewtypeOptionExternal>(
        &[
            json!({"x": 1, "K": 1}),
            json!({"x": 1, "J": 1}),
            json!({"x": 1, "K": 1, "J": 1}),
            json!({"x": 1, "K": 1, "zz": 1}),
        ],
        &[true, true, false, false],
    );
}

#[test]
fn a_denying_parent_of_a_newtype_over_an_optional_external_enum_is_an_error_in_openapi_30() {
    let actual: Result<GeneratedSchema, Vec<ReverseCodeGenError>> =
        generated::<DeniesBesideNewtypeOptionExternal>(TargetDialect::OpenApi30);
    assert!(
        matches!(
            actual.as_ref().map_err(Vec::as_slice),
            Err([ReverseCodeGenError::UnrepresentableKeyword { keyword, .. }])
                if keyword == "unevaluatedProperties"
        ),
        "{actual:?}"
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NewtypeOptionExternalBesideMap {
    #[serde(flatten)]
    inner: NewtypeOptionExternal,
    #[serde(flatten)]
    rest: BTreeMap<String, u8>,
}

// The map may read the enum's keys too, as beside the enum itself. Drafts 4-7 and OpenAPI 3.0 also
// report the parent's `unevaluatedProperties`, which they lack.
#[test]
fn a_newtype_over_an_optional_external_enum_beside_a_map_is_a_key_order_error() {
    let expected: Vec<ReverseCodeGenError> = vec![ReverseCodeGenError::FlattenKeyOrder {
        parent: "NewtypeOptionExternalBesideMap".to_string(),
        field: "inner".to_string(),
        keys: vec!["J".to_string(), "K".to_string()],
    }];
    for target in EVERY_TARGET.into_iter().chain([TargetDialect::OpenApi30]) {
        let actual: Vec<ReverseCodeGenError> = generated::<NewtypeOptionExternalBesideMap>(target)
            .expect_err("key order")
            .into_iter()
            .filter(|error: &ReverseCodeGenError| {
                !matches!(
                    error,
                    ReverseCodeGenError::UnrepresentableKeyword { keyword, .. }
                        if keyword == "unevaluatedProperties"
                )
            })
            .collect();
        assert_eq!(expected, actual, "{target:?}");
    }
}

// --- Two merged fields that read one key ---

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "kind")]
enum AnyKind {
    #[serde(other)]
    Other,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TextKind {
    kind: String,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct LongKind {
    #[serde(flatten)]
    any: AnyKind,
    #[serde(flatten)]
    text: TextKind,
}

#[test]
fn a_key_a_tag_leaves_is_judged_by_the_later_struct_too() {
    assert_agrees::<LongKind>(
        &[json!({"kind": "a"}), json!({"kind": 7}), json!({})],
        &[true, false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "kind")]
enum OnlyA {
    A,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TwoTags {
    #[serde(flatten)]
    any: AnyKind,
    #[serde(flatten)]
    only: OnlyA,
}

#[test]
fn two_enums_with_one_tag_both_judge_it() {
    assert_agrees::<TwoTags>(
        &[json!({"kind": "A"}), json!({"kind": "B"}), json!({})],
        &[true, false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TextKindFirst {
    #[serde(flatten)]
    only: OnlyA,
    #[serde(flatten)]
    text: Option<TextKind>,
}

#[test]
fn an_optional_later_struct_leaves_the_key_to_the_tag() {
    assert_agrees::<TextKindFirst>(
        &[json!({"kind": "A"}), json!({"kind": "B"})],
        &[true, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NoKey {
    z: Option<u8>,
}

/// Reads `k` as a string from the whole map, so it leaves it to the next field.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TextK {
    k: String,
    #[serde(flatten)]
    z: NoKey,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NumK {
    k: u8,
}

type MaybeNumK = Option<NumK>;

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NewtypeNumK(Option<NumK>);

#[derive(Deserialize, ToJsonSchema)]
#[serde(transparent)]
#[expect(dead_code)]
struct TransparentNumK {
    inner: Option<NumK>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensNumK {
    #[serde(flatten)]
    n: Option<NumK>,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensAliasedNumK {
    #[serde(flatten)]
    n: MaybeNumK,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TaggedNumK {
    A {
        #[serde(flatten)]
        n: Option<NumK>,
        #[serde(flatten)]
        rest: BTreeMap<String, Value>,
    },
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TaggedNewtypeNumK {
    A(FlattensNumK),
}

/// Asserts, on every target, that `{first, second}` (both flattened) agrees with serde.
macro_rules! assert_pair_agrees {
    ($first:ty, $second:ty, $instances:expr, $expected:expr) => {{
        #[derive(Deserialize, ToJsonSchema)]
        #[expect(dead_code)]
        struct Pair {
            #[serde(flatten)]
            first: $first,
            #[serde(flatten)]
            second: $second,
        }
        assert_agrees::<Pair>($instances, $expected);
    }};
}

#[test]
fn a_later_struct_that_must_read_the_key_judges_it_too() {
    assert_pair_agrees!(
        TextK,
        NumK,
        &[json!({"k": "A"}), json!({"k": 1})],
        &[false, false]
    );
}

#[test]
fn a_later_alias_of_an_option_leaves_the_key_to_the_first() {
    assert_pair_agrees!(
        TextK,
        MaybeNumK,
        &[json!({"k": "A"}), json!({"k": 1})],
        &[true, false]
    );
}

#[test]
fn a_later_boxed_option_leaves_the_key_to_the_first() {
    assert_pair_agrees!(
        TextK,
        Box<Option<NumK>>,
        &[json!({"k": "A"}), json!({"k": 1})],
        &[true, false]
    );
}

#[test]
fn a_later_newtype_over_an_option_leaves_the_key_to_the_first() {
    assert_pair_agrees!(
        TextK,
        NewtypeNumK,
        &[json!({"k": "A"}), json!({"k": 1})],
        &[true, false]
    );
}

#[test]
fn a_later_transparent_struct_over_an_option_leaves_the_key_to_the_first() {
    assert_pair_agrees!(
        TextK,
        TransparentNumK,
        &[json!({"k": "A"}), json!({"k": 1})],
        &[true, false]
    );
}

#[test]
fn a_later_struct_that_flattens_an_option_leaves_the_key_to_the_first() {
    assert_pair_agrees!(
        TextK,
        FlattensNumK,
        &[json!({"k": "A"}), json!({"k": 1})],
        &[true, false]
    );
}

#[test]
fn a_later_struct_that_flattens_an_alias_of_an_option_leaves_the_key_to_the_first() {
    assert_pair_agrees!(
        TextK,
        FlattensAliasedNumK,
        &[json!({"k": "A"}), json!({"k": 1})],
        &[true, false]
    );
}

#[test]
fn a_later_enum_variant_that_flattens_an_option_leaves_the_key_to_the_first() {
    assert_pair_agrees!(
        TextK,
        TaggedNumK,
        &[json!({"t": "A", "k": "A"}), json!({"t": "A", "k": 1})],
        &[true, false]
    );
}

#[test]
fn a_later_enum_payload_that_flattens_an_option_leaves_the_key_to_the_first() {
    assert_pair_agrees!(
        TextK,
        TaggedNewtypeNumK,
        &[json!({"t": "A", "k": "A"}), json!({"t": "A", "k": 1})],
        &[true, false]
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NumKBesideOption {
    k: u8,
    #[serde(flatten)]
    o: Option<NoKey>,
}

#[test]
fn a_later_struct_that_flattens_an_option_judges_its_own_key_too() {
    assert_pair_agrees!(
        TextK,
        NumKBesideOption,
        &[json!({"k": "A"}), json!({"k": 1})],
        &[false, false]
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensNumKBesideOption {
    #[serde(flatten)]
    n: NumKBesideOption,
}

#[test]
fn a_later_struct_that_flattens_a_struct_with_an_option_judges_its_key_too() {
    assert_pair_agrees!(
        TextK,
        FlattensNumKBesideOption,
        &[json!({"k": "A"}), json!({"k": 1})],
        &[false, false]
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionThenNumK {
    #[serde(flatten)]
    o: Option<NoKey>,
    #[serde(flatten)]
    n: NumK,
}

#[test]
fn a_later_struct_that_flattens_a_struct_after_an_option_judges_its_key_too() {
    assert_pair_agrees!(
        TextK,
        OptionThenNumK,
        &[json!({"k": "A"}), json!({"k": 1})],
        &[false, false]
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionNumKThenTextK {
    #[serde(flatten)]
    n: Option<FlattensNumK>,
    #[serde(flatten)]
    text: TextK,
}

// The schema has the `Option`'s schema for `k`, so it does not say what `text` reads.
#[test]
fn a_later_struct_that_flattens_an_option_of_the_same_key_leaves_the_key_to_the_first() {
    let schema: Value = generated::<TextThenOptionNumKThenTextK>(TargetDialect::Draft202012)
        .expect("schema")
        .to_value();
    let expected: Value = json!({"type": "string"});
    let actual: &Value = &schema["properties"]["k"];
    assert_eq!(&expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TextThenOptionNumKThenTextK {
    #[serde(flatten)]
    first: TextK,
    #[serde(flatten)]
    second: OptionNumKThenTextK,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TaggedNumKBesideOption {
    A {
        k: u8,
        #[serde(flatten)]
        o: Option<NoKey>,
    },
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TaggedPayloadBesideOption {
    A(NumKBesideOption),
}

#[test]
fn a_later_enum_variant_that_flattens_an_option_judges_its_own_key_too() {
    let instances: [Value; 2] = [json!({"t": "A", "k": "A"}), json!({"t": "A", "k": 1})];
    assert_pair_agrees!(TextK, TaggedNumKBesideOption, &instances, &[false, false]);
    assert_pair_agrees!(
        TextK,
        TaggedPayloadBesideOption,
        &instances,
        &[false, false]
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NumKind {
    kind: u8,
}

type MaybeNumKind = Option<NumKind>;

#[test]
fn a_later_alias_of_an_option_leaves_the_key_to_a_tag() {
    assert_pair_agrees!(
        OnlyA,
        MaybeNumKind,
        &[json!({"kind": "A"}), json!({"kind": 1})],
        &[true, false]
    );
}

#[test]
fn openapi_30_joins_both_schemas_of_the_key() {
    let schema: Value = generated::<LongKind>(TargetDialect::OpenApi30)
        .expect("schema")
        .to_value();
    let expected: Value = json!({"type": "string"});
    let actual: &Value = &schema["properties"]["kind"]["allOf"][1];
    assert_eq!(&expected, actual);
}

// --- An `Option` anywhere in a flattened field's type reads as one the field names itself ---

/// An `Option` of `$inner`, and every type serde reads as one.
macro_rules! options_of {
    ($module:ident, $inner:ty) => {
        mod $module {
            use super::*;

            pub type Inner = $inner;
            pub type Alias = Option<$inner>;

            #[derive(Deserialize, ToJsonSchema)]
            #[expect(dead_code)]
            pub struct Newtype(Option<$inner>);

            #[derive(Deserialize, ToJsonSchema)]
            #[expect(dead_code)]
            pub struct NewtypeOfBox(Box<Option<Box<$inner>>>);

            #[derive(Deserialize, ToJsonSchema)]
            #[serde(transparent)]
            #[expect(dead_code)]
            pub struct Transparent {
                inner: Option<$inner>,
            }

            #[derive(Deserialize, ToJsonSchema)]
            #[expect(dead_code)]
            pub struct NewtypeOfTransparent(Transparent);

            #[derive(Deserialize, ToJsonSchema)]
            #[serde(from = "Option<Inner>")]
            pub struct From;

            impl std::convert::From<Option<Inner>> for From {
                fn from(_: Option<Inner>) -> Self {
                    From
                }
            }

            #[derive(Deserialize, ToJsonSchema)]
            #[serde(try_from = "Newtype")]
            pub struct TryFrom;

            impl std::convert::TryFrom<Newtype> for TryFrom {
                type Error = String;

                fn try_from(_: Newtype) -> Result<Self, Self::Error> {
                    Ok(TryFrom)
                }
            }
        }
    };
}

options_of!(optional_struct, NumK);
options_of!(optional_external, ExternalKOrJ);
options_of!(optional_flattening, FlatteningKOrJ);
options_of!(optional_internal, TaggedNumK);
options_of!(optional_untagged, UntaggedAB);
options_of!(optional_map, BTreeMap<String, u8>);

/// What serde and a target's document say of each instance, or the errors the target reports.
type Verdicts = Result<(Vec<bool>, Vec<bool>, String), Vec<ReverseCodeGenError>>;

/// The [`Verdicts`] on each target of `T`, whose fields are all read by serde.
fn verdicts<T: ToJsonSchema + for<'de> Deserialize<'de>>(instances: &[Value]) -> Vec<Verdicts> {
    let serde: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| T::deserialize(instance).is_ok())
        .collect();
    EVERY_TARGET
        .into_iter()
        .chain([TargetDialect::OpenApi30])
        .map(|target: TargetDialect| {
            generated::<T>(target).map(|generated: GeneratedSchema| {
                let model: Schema = Schema::from(generated.schema().clone());
                (
                    serde.clone(),
                    accepts(&model, instances),
                    generated.to_value().to_string(),
                )
            })
        })
        .collect()
}

/// The [`verdicts`] of every kind of parent that flattens a `$ty`.
macro_rules! parents_of {
    ($ty:ty) => {{
        #[derive(Deserialize, ToJsonSchema)]
        #[expect(dead_code)]
        struct Open {
            x: u8,
            #[serde(flatten)]
            inner: $ty,
        }
        #[derive(Deserialize, ToJsonSchema)]
        #[serde(deny_unknown_fields)]
        #[expect(dead_code)]
        struct Denies {
            x: u8,
            #[serde(flatten)]
            inner: $ty,
        }
        #[derive(Deserialize, ToJsonSchema)]
        #[expect(dead_code)]
        struct BesideMap {
            x: u8,
            #[serde(flatten)]
            inner: $ty,
            #[serde(flatten)]
            rest: BTreeMap<String, Value>,
        }
        #[derive(Deserialize, ToJsonSchema)]
        #[serde(deny_unknown_fields)]
        #[expect(dead_code)]
        struct DeniesBesideMap {
            #[serde(flatten)]
            inner: $ty,
            #[serde(flatten)]
            rest: BTreeMap<String, Value>,
        }
        #[derive(Deserialize, ToJsonSchema)]
        #[expect(dead_code)]
        struct AfterReader {
            #[serde(flatten)]
            text: TextK,
            #[serde(flatten)]
            inner: $ty,
        }
        #[derive(Deserialize, ToJsonSchema)]
        #[expect(dead_code)]
        struct BeforeReader {
            #[serde(flatten)]
            inner: $ty,
            #[serde(flatten)]
            x: SecondX,
        }
        #[derive(Deserialize, ToJsonSchema)]
        #[expect(dead_code)]
        struct Nested {
            #[serde(flatten)]
            open: Open,
            #[serde(flatten)]
            rest: BTreeMap<String, Value>,
        }
        #[derive(Deserialize, ToJsonSchema)]
        #[serde(tag = "outer")]
        #[expect(dead_code)]
        enum InVariant {
            V {
                #[serde(flatten)]
                inner: $ty,
            },
        }
        let instances: Vec<Value> = flattened_instances();
        [
            verdicts::<Open>(&instances),
            verdicts::<Denies>(&instances),
            verdicts::<BesideMap>(&instances),
            verdicts::<DeniesBesideMap>(&instances),
            verdicts::<AfterReader>(&instances),
            verdicts::<BeforeReader>(&instances),
            verdicts::<Nested>(&instances),
            verdicts::<InVariant>(&instances),
        ]
    }};
}

/// Objects that each type of [`options_of`] reads, reads as `None`, or leaves in part.
fn flattened_instances() -> Vec<Value> {
    let mut instances: Vec<Value> = Vec::new();
    for inner in [
        json!({}),
        json!({"k": 1}),
        json!({"k": "s"}),
        json!({"K": 1}),
        json!({"K": "s"}),
        json!({"J": 1, "K": "s"}),
        json!({"t": "A", "k": 1}),
        json!({"t": "B"}),
        json!({"a": 1}),
        json!({"b": "s"}),
        json!({"z": 300}),
    ] {
        for with in [json!({}), json!({"x": 1}), json!({"outer": "V"})] {
            let mut instance: Value = inner.clone();
            if let (Value::Object(instance), Value::Object(with)) = (&mut instance, with) {
                instance.extend(with);
            }
            instances.push(instance);
        }
    }
    instances
}

/// Asserts that every parent of each type in `$module` has the schema, the errors and serde's
/// verdicts of the parent whose field names the `Option` itself.
macro_rules! assert_reads_as_an_option {
    ($module:ident) => {{
        let expected: [Vec<Verdicts>; 8] = parents_of!(Option<$module::Inner>);
        assert_eq!(expected, parents_of!($module::Alias), "alias");
        assert_eq!(expected, parents_of!(Box<$module::Alias>), "box");
        assert_eq!(expected, parents_of!(Option<$module::Alias>), "option");
        assert_eq!(expected, parents_of!($module::Newtype), "newtype");
        assert_eq!(expected, parents_of!($module::NewtypeOfBox), "boxes");
        assert_eq!(expected, parents_of!($module::Transparent), "transparent");
        assert_eq!(
            expected,
            parents_of!($module::NewtypeOfTransparent),
            "newtype of transparent"
        );
        assert_eq!(expected, parents_of!($module::From), "from");
        assert_eq!(expected, parents_of!($module::TryFrom), "try_from");
    }};
}

#[test]
fn a_flattened_type_read_as_an_optional_struct_has_the_schema_of_the_option() {
    assert_reads_as_an_option!(optional_struct);
}

#[test]
fn a_flattened_type_read_as_an_optional_external_enum_has_the_schema_of_the_option() {
    assert_reads_as_an_option!(optional_external);
}

#[test]
fn a_flattened_type_read_as_an_optional_flattening_struct_has_the_schema_of_the_option() {
    assert_reads_as_an_option!(optional_flattening);
}

#[test]
fn a_flattened_type_read_as_an_optional_internal_enum_has_the_schema_of_the_option() {
    assert_reads_as_an_option!(optional_internal);
}

#[test]
fn a_flattened_type_read_as_an_optional_untagged_enum_has_the_schema_of_the_option() {
    assert_reads_as_an_option!(optional_untagged);
}

#[test]
fn a_flattened_type_read_as_an_optional_map_has_the_schema_of_the_option() {
    assert_reads_as_an_option!(optional_map);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensNewtypeNumK {
    x: i64,
    #[serde(flatten)]
    inner: NewtypeNumK,
}

#[test]
fn a_flattened_newtype_over_an_option_accepts_an_object_without_its_keys() {
    assert_agrees::<FlattensNewtypeNumK>(
        &[
            json!({"x": 1}),
            json!({"x": 1, "k": 1}),
            json!({"x": 1, "k": "s"}),
            json!({"k": 1}),
        ],
        &[true, true, true, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensBoxedOption {
    x: i64,
    #[serde(flatten)]
    inner: Box<Option<NumK>>,
}

#[test]
fn a_flattened_boxed_option_accepts_an_object_without_its_keys() {
    assert_agrees::<FlattensBoxedOption>(
        &[json!({"x": 1}), json!({"x": 1, "k": 1}), json!({"k": 1})],
        &[true, true, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensFromOptionMap {
    x: i64,
    #[serde(flatten)]
    inner: optional_map::From,
}

#[test]
fn a_flattened_type_read_from_an_optional_map_accepts_any_value() {
    assert_agrees::<FlattensFromOptionMap>(
        &[
            json!({"x": 1}),
            json!({"x": 1, "k": 1}),
            json!({"x": 1, "k": "s"}),
            json!({"k": 1}),
        ],
        &[true, true, true, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NewtypeFlatteningKOrJ(Option<FlatteningKOrJ>);

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NewtypeFlatteningBesideMap {
    #[serde(flatten)]
    n: NewtypeFlatteningKOrJ,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

// serde gives `None` when the first key does not match, so the order decides nothing.
#[test]
fn a_newtype_over_an_optional_flattening_struct_beside_a_map_accepts_either_key_order() {
    assert_agrees_on::<NewtypeFlatteningBesideMap>(
        &UNEVALUATED_TARGETS,
        &[
            json!({"J": 1, "K": "s"}),
            json!({"K": "s", "J": 1}),
            json!({"z": 1}),
        ],
        &[true, true, true],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OverriddenOption {
    x: i64,
    #[serde(flatten)]
    #[json_schema(with = "NumK")]
    inner: Option<SecondX>,
}

#[test]
fn a_flattened_option_with_the_schema_of_another_type_requires_none_of_its_keys() {
    let expected: Value = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "k": true,
            "x": {"type": "integer", "minimum": i64::MIN, "maximum": i64::MAX}
        },
        "required": ["x"],
        "additionalProperties": false
    });
    let actual: Value = generated::<OverriddenOption>(TargetDialect::Draft202012)
        .expect("schema")
        .to_value();
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TaggedOptionalNumK {
    A(NewtypeNumK),
}

// serde reads the payload from a value that is there, so it is never `None`.
#[test]
fn a_later_enum_payload_that_is_a_newtype_over_an_option_judges_the_key_too() {
    assert_pair_agrees!(
        TextK,
        TaggedOptionalNumK,
        &[json!({"t": "A", "k": "A"}), json!({"t": "A", "k": 1})],
        &[false, false]
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code)]
struct DeniesAllButK {
    k: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NewtypeDeniesAllButK(DeniesAllButK);

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[json_schema(flatten_single_entry)]
#[expect(dead_code)]
enum OnlyNewtypeDenies {
    A(NewtypeDeniesAllButK),
}

#[test]
fn a_flattened_enum_whose_payload_is_a_newtype_denies_the_keys_the_payload_denies() {
    assert_pair_agrees!(
        OnlyNewtypeDenies,
        SecondX,
        &[json!({"k": 1, "x": 1}), json!({"k": 1})],
        &[false, false]
    );
}

// --- An `Option` of a type that reads the whole map takes no key, so it judges none ---

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct ZKey {
    z: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(tag = "t")]
#[expect(dead_code)]
enum TaggedK {
    A { k: u8 },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NumTBesideOption {
    t: u8,
    #[serde(flatten)]
    n: Option<ZKey>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NumTBesideNullable {
    t: u8,
    #[serde(flatten)]
    n: Nullable<ZKey>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionThenTag {
    #[serde(flatten)]
    a: Option<NumTBesideOption>,
    #[serde(flatten)]
    b: TaggedK,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionOfNullableThenTag {
    #[serde(flatten)]
    a: Option<NumTBesideNullable>,
    #[serde(flatten)]
    b: TaggedK,
}

#[test]
fn a_later_tag_alone_judges_the_key_an_optional_whole_map_reader_leaves() {
    assert_agrees::<OptionThenTag>(
        &[json!({"t": "A", "k": 1}), json!({"t": 1, "k": 1})],
        &[true, false],
    );
}

#[test]
fn a_later_tag_alone_judges_the_key_an_optional_reader_with_a_nullable_leaves() {
    assert_agrees_on::<OptionOfNullableThenTag>(
        &UNEVALUATED_TARGETS,
        &[json!({"t": "A", "k": 1}), json!({"t": 1, "k": 1})],
        &[true, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TextJBesideOption {
    j: String,
    #[serde(flatten)]
    n: Option<ZKey>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TextJBesideNullable {
    j: String,
    #[serde(flatten)]
    n: Nullable<ZKey>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionThenNumbers {
    #[serde(flatten)]
    a: Option<TextJBesideOption>,
    #[serde(flatten)]
    m: BTreeMap<String, u8>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionOfNullableThenNumbers {
    #[serde(flatten)]
    a: Option<TextJBesideNullable>,
    #[serde(flatten)]
    m: BTreeMap<String, u8>,
}

#[test]
fn a_later_map_alone_judges_the_key_an_optional_whole_map_reader_leaves() {
    assert_agrees::<OptionThenNumbers>(
        &[json!({"j": 1}), json!({"j": "s"}), json!({})],
        &[true, false, true],
    );
}

#[test]
fn a_later_map_alone_judges_the_key_an_optional_reader_with_a_nullable_leaves() {
    assert_agrees_on::<OptionOfNullableThenNumbers>(
        &UNEVALUATED_TARGETS,
        &[json!({"j": 1}), json!({"j": "s"}), json!({})],
        &[true, false, true],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NumKBesideZ {
    k: u8,
    #[serde(flatten)]
    p: ZKey,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TextKBesideOptionalZ {
    k: String,
    #[serde(flatten)]
    p: Option<ZKey>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionThenTextK {
    #[serde(flatten)]
    a: Option<NumKBesideZ>,
    #[serde(flatten)]
    b: TextKBesideOptionalZ,
}

#[test]
fn a_later_struct_alone_judges_the_key_an_optional_whole_map_reader_leaves() {
    assert_agrees::<OptionThenTextK>(
        &[json!({"k": "s"}), json!({"k": 1}), json!({})],
        &[true, false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TagBesideOption {
    #[serde(flatten)]
    e: TaggedK,
    #[serde(flatten)]
    o: Option<ZKey>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TextKOnly {
    k: String,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsTextK {
    #[serde(flatten)]
    g: TextKOnly,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct TextKThenTag {
    #[serde(flatten)]
    h: HoldsTextK,
    #[serde(flatten)]
    e: TagBesideOption,
}

#[test]
fn a_one_variant_enum_beside_an_option_judges_its_key_too() {
    assert_agrees::<TextKThenTag>(
        &[json!({"k": "A", "t": "A"}), json!({"k": 1, "t": "A"})],
        &[false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NewtypeNumbers(Option<BTreeMap<String, u8>>);

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum UntaggedK {
    A { k: u8 },
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OptionalUntaggedBesideNumbers {
    #[serde(flatten)]
    a: Option<UntaggedK>,
    #[serde(flatten)]
    m: NewtypeNumbers,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensOptionalNumbers {
    #[serde(flatten)]
    a: OptionalUntaggedBesideNumbers,
}

#[test]
fn an_optional_map_of_a_flattened_struct_reads_any_key() {
    assert_agrees_where_expressible::<FlattensOptionalNumbers>(
        &[json!({"x": 1}), json!({"x": "s"})],
        &[true, true],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(non_camel_case_types, dead_code)]
enum LowerKOrJ {
    k(u8),
    j(u8),
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct LowerKAndJ {
    k: u8,
    j: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct NullableEnumThenBoth {
    #[serde(flatten)]
    a: Nullable<LowerKOrJ>,
    #[serde(flatten)]
    b: LowerKAndJ,
}

#[test]
fn a_flattened_nullable_enum_is_no_key_order_error_where_no_order_reads() {
    let texts: [&str; 5] = [
        r#"{"k": 1, "j": 1}"#,
        r#"{"j": 1, "k": 1}"#,
        r#"{"k": 1}"#,
        r#"{"j": 1}"#,
        "{}",
    ];
    let serde: [bool; 5] =
        texts.map(|text: &str| serde_json::from_str::<NullableEnumThenBoth>(text).is_ok());
    let schema: Schema = Schema::from(NullableEnumThenBoth::json_schema().expect("schema"));
    let actual: [bool; 5] = texts.map(|text: &str| {
        let instance: Value = serde_json::from_str(text).expect("JSON");
        json_schema_rs::validate(&schema, &instance).is_ok()
    });
    assert_eq!(([false; 5], [false; 5]), (serde, actual));
}
