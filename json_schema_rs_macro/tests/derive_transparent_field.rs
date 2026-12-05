//! Integration test: a `#[serde(transparent)]` struct is read as the one field serde picks for
//! it: not `skip` / `skip_deserializing`, no field-level `default` and not a `PhantomData`,
//! wherever that field stands. Its schema, its flattened schema, the keys it takes flattened and
//! whether an absent key reads as it all follow that field. The agreement tests run the same
//! instances through serde and through the derived schema, on every target, for the model
//! (`schema()`) and the target document (`to_value()`) alike. A type that derives only
//! `Serialize`, where serde's `Deserialize` checks do not apply, reads its first kept field when
//! no field or more than one qualifies.

use json_schema_rs::{
    GeneratedSchema, ReverseCodeGenResult, ReverseCodeGenSettings, Schema, SchemaGenerator,
    TargetDialect, ToJsonSchema,
};
use json_schema_rs_macro::ToJsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::marker::PhantomData;

/// Every target whose documents the validator reads.
const EVERY_TARGET: [TargetDialect; 6] = [
    TargetDialect::Draft04,
    TargetDialect::Draft06,
    TargetDialect::Draft07,
    TargetDialect::Draft201909,
    TargetDialect::Draft202012,
    TargetDialect::OpenApi31,
];

/// Whether `schema` accepts each instance.
fn accepts(schema: &Schema, instances: &[Value]) -> Vec<bool> {
    instances
        .iter()
        .map(|instance: &Value| json_schema_rs::validate(schema, instance).is_ok())
        .collect()
}

/// Asserts that serde reads `T` from `instances` as `expected` says, and that, on every target,
/// the model and the document of `T` accept the same ones.
fn assert_agrees<T: ToJsonSchema + for<'de> Deserialize<'de>>(
    instances: &[Value],
    expected: &[bool],
) {
    let serde: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| T::deserialize(instance).is_ok())
        .collect();
    assert_eq!(expected, serde.as_slice(), "serde's verdicts");
    for target in EVERY_TARGET {
        let generated: GeneratedSchema = SchemaGenerator::new(ReverseCodeGenSettings {
            dialect: Some(target),
            ..ReverseCodeGenSettings::default()
        })
        .into_root_schema_for::<T>()
        .expect("schema");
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

/// A number, a string and `null`: serde reads a struct transparent over a `u8` only from the
/// number, and one over a `String` only from the string.
fn scalars() -> [Value; 3] {
    [json!(1), json!("x"), json!(null)]
}

const READS_NUMBER: [bool; 3] = [true, false, false];

fn default_string() -> String {
    "d".to_string()
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(transparent)]
#[expect(dead_code)]
struct DefaultBeforeRead {
    #[serde(default)]
    a: String,
    b: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(transparent)]
#[expect(dead_code)]
struct DefaultPathBeforeRead {
    #[serde(default = "default_string")]
    a: String,
    b: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(transparent)]
#[expect(dead_code)]
struct SkipDeserializingBeforeRead {
    #[serde(skip_deserializing)]
    a: String,
    b: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(transparent)]
#[expect(dead_code)]
struct SkipBeforeRead {
    #[serde(skip)]
    a: String,
    b: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(transparent)]
#[expect(dead_code)]
struct PhantomBeforeRead {
    a: PhantomData<String>,
    b: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(transparent)]
#[expect(dead_code)]
struct TupleReadBeforeDefault(u8, #[serde(default)] String);

#[derive(Deserialize, ToJsonSchema)]
#[serde(transparent)]
#[expect(dead_code)]
struct TuplePhantomBeforeRead(std::marker::PhantomData<String>, u8);

#[derive(Default, Deserialize, ToJsonSchema)]
#[serde(transparent, default)]
#[expect(dead_code)]
struct ContainerDefaultAndFieldDefaultBeforeRead {
    #[serde(default)]
    a: String,
    b: u8,
}

#[derive(Default, Deserialize, ToJsonSchema)]
#[serde(transparent, default)]
#[expect(dead_code)]
struct ContainerDefaultOnly {
    b: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(transparent)]
#[expect(dead_code)]
struct ReadBeforeDefault {
    b: u8,
    #[serde(default)]
    a: String,
}

#[test]
fn a_defaulted_field_before_the_read_field_is_passed_over() {
    assert_agrees::<DefaultBeforeRead>(&scalars(), &READS_NUMBER);
}

#[test]
fn a_field_with_a_default_function_before_the_read_field_is_passed_over() {
    assert_agrees::<DefaultPathBeforeRead>(&scalars(), &READS_NUMBER);
}

#[test]
fn a_skip_deserializing_field_before_the_read_field_is_passed_over() {
    assert_agrees::<SkipDeserializingBeforeRead>(&scalars(), &READS_NUMBER);
}

#[test]
fn a_skipped_field_before_the_read_field_is_passed_over() {
    assert_agrees::<SkipBeforeRead>(&scalars(), &READS_NUMBER);
}

#[test]
fn a_phantom_data_field_before_the_read_field_is_passed_over() {
    assert_agrees::<PhantomBeforeRead>(&scalars(), &READS_NUMBER);
}

#[test]
fn a_defaulted_tuple_field_after_the_read_field_is_passed_over() {
    assert_agrees::<TupleReadBeforeDefault>(&scalars(), &READS_NUMBER);
}

#[test]
fn a_phantom_data_tuple_field_by_its_full_path_is_passed_over() {
    assert_agrees::<TuplePhantomBeforeRead>(&scalars(), &READS_NUMBER);
}

#[test]
fn a_container_default_beside_a_defaulted_field_reads_the_other_field() {
    assert_agrees::<ContainerDefaultAndFieldDefaultBeforeRead>(&scalars(), &READS_NUMBER);
}

#[test]
fn a_container_default_leaves_the_one_field_read() {
    assert_agrees::<ContainerDefaultOnly>(&scalars(), &READS_NUMBER);
}

#[test]
fn a_defaulted_field_after_the_read_field_is_passed_over() {
    assert_agrees::<ReadBeforeDefault>(&scalars(), &READS_NUMBER);
}

#[test]
fn the_read_field_gives_the_same_schema_wherever_it_stands() {
    let expected: ReverseCodeGenResult = ReadBeforeDefault::json_schema();
    let actual: ReverseCodeGenResult = DefaultBeforeRead::json_schema();
    assert_eq!(expected, actual);
}

// --- Absent keys: `READS_ABSENT` is the read field's ---

#[derive(Deserialize, ToJsonSchema)]
#[serde(transparent)]
#[expect(dead_code)]
struct OptionAfterDefaultedNumber {
    #[serde(default)]
    a: u8,
    b: Option<u8>,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(transparent)]
#[expect(dead_code)]
struct NumberAfterDefaultedOption {
    #[serde(default)]
    a: Option<u8>,
    b: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsOptionAfterDefaultedNumber {
    t: OptionAfterDefaultedNumber,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct HoldsNumberAfterDefaultedOption {
    t: NumberAfterDefaultedOption,
}

#[test]
fn an_absent_key_reads_as_the_read_field_when_it_is_an_option() {
    assert_agrees::<HoldsOptionAfterDefaultedNumber>(
        &[json!({}), json!({"t": null}), json!({"t": 1})],
        &[true, true, true],
    );
}

#[test]
fn an_absent_key_is_required_when_the_read_field_is_not_an_option() {
    assert_agrees::<HoldsNumberAfterDefaultedOption>(
        &[json!({}), json!({"t": null}), json!({"t": 1})],
        &[false, false, true],
    );
}

// --- Flattened: the read field's flattened schema and keys ---

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct AKey {
    a: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct BKey {
    b: u8,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(transparent)]
#[expect(dead_code)]
struct BKeyAfterDefaultedAKey {
    #[serde(default = "a_key")]
    a: AKey,
    b: BKey,
}

fn a_key() -> AKey {
    AKey { a: 0 }
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensTransparent {
    x: u8,
    #[serde(flatten)]
    t: BKeyAfterDefaultedAKey,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattensTransparentThenMap {
    #[serde(flatten)]
    t: BKeyAfterDefaultedAKey,
    #[serde(flatten)]
    rest: BTreeMap<String, String>,
}

#[test]
fn a_flattened_transparent_struct_has_the_read_fields_flattened_schema() {
    assert_agrees::<FlattensTransparent>(
        &[
            json!({"x": 1, "b": 2}),
            json!({"x": 1, "a": 2}),
            json!({"x": 1}),
        ],
        &[true, false, false],
    );
}

#[test]
fn a_flattened_transparent_struct_takes_the_read_fields_keys() {
    assert_agrees::<FlattensTransparentThenMap>(
        &[
            json!({"b": 1}),
            json!({"b": 1, "a": "s"}),
            json!({"b": 1, "a": 2}),
            json!({"a": "s"}),
        ],
        &[true, true, false, false],
    );
}

/// Asserts that, on every target, the model and the document of `T` accept exactly the
/// instances `expected` marks: for a type serde only writes, with no `Deserialize` to ask.
fn assert_schema_accepts<T: ToJsonSchema>(instances: &[Value], expected: &[bool]) {
    for target in EVERY_TARGET {
        let generated: GeneratedSchema = SchemaGenerator::new(ReverseCodeGenSettings {
            dialect: Some(target),
            ..ReverseCodeGenSettings::default()
        })
        .into_root_schema_for::<T>()
        .expect("schema");
        let model: Schema = Schema::from(generated.schema().clone());
        let text: String = generated.to_value().to_string();
        let document: Schema = Schema::try_from(text.as_str()).expect("parse");
        assert_eq!(
            expected,
            accepts(&model, instances).as_slice(),
            "{target:?} model: {text}"
        );
        assert_eq!(
            expected,
            accepts(&document, instances).as_slice(),
            "{target:?} document: {text}"
        );
    }
}

// serde's `Deserialize` derive rejects the next two (no field it reads, two fields it reads),
// but without `Deserialize` they are valid serde, so they must build: the first kept field is
// read.

#[derive(serde::Serialize, ToJsonSchema)]
#[serde(transparent)]
struct SerializeOnlyDefaulted {
    #[serde(default)]
    a: u8,
}

#[derive(serde::Serialize, ToJsonSchema)]
#[serde(transparent)]
#[expect(dead_code)]
struct SerializeOnlyTwoRead(u8, #[serde(skip_serializing)] u8);

#[test]
fn a_serialize_only_struct_with_only_a_defaulted_field_reads_it() {
    assert_schema_accepts::<SerializeOnlyDefaulted>(&scalars(), &READS_NUMBER);
    assert_eq!(
        json!(1),
        serde_json::to_value(SerializeOnlyDefaulted { a: 1 }).expect("serialize")
    );
}

#[test]
fn a_serialize_only_struct_with_two_read_fields_reads_the_first() {
    assert_schema_accepts::<SerializeOnlyTwoRead>(&scalars(), &READS_NUMBER);
    assert_eq!(
        json!(1),
        serde_json::to_value(SerializeOnlyTwoRead(1, 2)).expect("serialize")
    );
}
