//! Integration test: a derived struct requires a field's key exactly when serde (and our own
//! `Deserialize` derive) rejects its absence. serde asks the field's type: an `Option` reads an
//! absent key as `None`, and so does every type that reads as one (`Box`, an alias, a
//! `transparent` struct, a `from` type), but a newtype struct does not. The agreement tests run
//! the same instances through serde and through the derived schema, on every target.

use json_schema_rs::{
    GeneratedSchema, JsonSchema, JsonType, Nullable, ReverseCodeGenResult, ReverseCodeGenSettings,
    Schema, SchemaGenerator, TargetDialect, ToJsonSchema,
};
use json_schema_rs_macro::ToJsonSchema;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex, RwLock};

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

/// Asserts that serde reads `T` from `instances` as `expected` says, and that the model
/// (`schema()`) and the document (`to_value()`) of `T` accept the same ones on every target.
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
        let generated: GeneratedSchema = generated::<T>(target);
        let model: Schema = Schema::from(generated.schema().clone());
        let text: String = generated.to_value().to_string();
        let document: Schema = Schema::try_from(text.as_str()).expect("parse");
        for (kind, schema) in [("model", &model), ("document", &document)] {
            let actual: Vec<bool> = instances
                .iter()
                .map(|instance: &Value| json_schema_rs::validate(schema, instance).is_ok())
                .collect();
            assert_eq!(serde, actual, "{target:?} {kind}: {text}");
        }
    }
}

/// A test that a struct whose only field `a` has type `$ty` (with the field's `$attr`) agrees
/// with serde on an absent, a `null` and a number `a`, with serde's verdicts `$expected`.
macro_rules! agrees {
    ($test:ident, $(#[$attr:meta])* $ty:ty, $expected:expr) => {
        #[test]
        fn $test() {
            #[derive(Deserialize, ToJsonSchema)]
            #[expect(dead_code)]
            struct Holder {
                $(#[$attr])*
                a: $ty,
            }
            assert_agrees::<Holder>(&[json!({}), json!({"a": null}), json!({"a": 1})], &$expected);
        }
    };
}

type Maybe = Option<u8>;

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Newtype(Option<u8>);

#[derive(Deserialize, ToJsonSchema)]
#[serde(transparent)]
#[expect(dead_code)]
struct TransparentTuple(Option<u8>);

#[derive(Deserialize, ToJsonSchema)]
#[serde(transparent)]
#[expect(dead_code)]
struct TransparentNamed {
    inner: Box<TransparentTuple>,
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(transparent)]
#[expect(dead_code)]
struct TransparentNewtype(Newtype);

#[derive(Deserialize, ToJsonSchema)]
#[serde(from = "Option<u8>")]
struct FromOption;

impl From<Option<u8>> for FromOption {
    fn from(_: Option<u8>) -> Self {
        FromOption
    }
}

#[derive(Deserialize, ToJsonSchema)]
#[serde(from = "u8")]
struct FromNumber;

impl From<u8> for FromNumber {
    fn from(_: u8) -> Self {
        FromNumber
    }
}

#[derive(Deserialize, ToJsonSchema)]
struct Unit;

#[derive(Deserialize, ToJsonSchema)]
#[serde(untagged)]
#[expect(dead_code)]
enum UntaggedOption {
    Number(Option<u8>),
}

/// A type with hand-written impls that reads an `Option`.
struct HandWritten;

impl<'de> Deserialize<'de> for HandWritten {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Option::<u8>::deserialize(deserializer).map(|_: Option<u8>| HandWritten)
    }
}

impl ToJsonSchema for HandWritten {
    const READS_ABSENT: bool = true;

    fn json_schema() -> ReverseCodeGenResult {
        Option::<u8>::json_schema()
    }
}

/// A type with a hand-written schema that says nothing of an absent key.
#[derive(Deserialize)]
#[expect(dead_code)]
struct HandWrittenNumber(u8);

impl ToJsonSchema for HandWrittenNumber {
    fn json_schema() -> ReverseCodeGenResult {
        Ok(JsonSchema {
            type_: Some(JsonType::Integer.into()),
            ..JsonSchema::default()
        })
    }
}

fn read_option<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Box<Option<u8>>, D::Error> {
    Option::deserialize(deserializer).map(Box::new)
}

fn read_nullable<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Nullable<u8>, D::Error> {
    Nullable::deserialize(deserializer)
}

fn read_plain_option<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u8>, D::Error> {
    Option::deserialize(deserializer)
}

/// Reads `Option<u8>` through `Option`'s own `Deserialize`.
mod plain_option {
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<u8>, D::Error> {
        super::read_plain_option(deserializer)
    }
}

#[expect(
    clippy::ref_option,
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's `serialize_with` signature"
)]
fn write_plain_option<S: serde::Serializer>(
    value: &Option<u8>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serde::Serialize::serialize(value, serializer)
}

mod boxed_option {
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Box<Option<u8>>, D::Error> {
        super::read_option(deserializer)
    }
}

const OPTIONAL: [bool; 3] = [true, true, true];
const REQUIRED: [bool; 3] = [false, true, true];
const REQUIRED_NOT_NULL: [bool; 3] = [false, false, true];
const REQUIRED_NULL: [bool; 3] = [false, true, false];

agrees!(a_boxed_option_is_optional, Box<Option<u8>>, OPTIONAL);
agrees!(
    a_twice_boxed_option_is_optional,
    Box<Box<Option<u8>>>,
    OPTIONAL
);
agrees!(an_alias_of_an_option_is_optional, Maybe, OPTIONAL);
agrees!(a_boxed_alias_of_an_option_is_optional, Box<Maybe>, OPTIONAL);
agrees!(a_nullable_is_optional, Nullable<u8>, OPTIONAL);
agrees!(a_boxed_nullable_is_optional, Box<Nullable<u8>>, OPTIONAL);
agrees!(a_transparent_option_is_optional, TransparentTuple, OPTIONAL);
agrees!(a_transparent_box_is_optional, TransparentNamed, OPTIONAL);
agrees!(a_from_option_is_optional, FromOption, OPTIONAL);
agrees!(a_hand_written_option_is_optional, HandWritten, OPTIONAL);
agrees!(a_newtype_of_an_option_is_required, Newtype, REQUIRED);
agrees!(
    a_transparent_newtype_is_required,
    TransparentNewtype,
    REQUIRED
);
agrees!(an_untagged_option_is_required, UntaggedOption, REQUIRED);
agrees!(a_value_is_required, Value, REQUIRED);
agrees!(a_boxed_number_is_required, Box<u8>, REQUIRED_NOT_NULL);
agrees!(a_from_number_is_required, FromNumber, REQUIRED_NOT_NULL);
agrees!(
    a_hand_written_number_is_required,
    HandWrittenNumber,
    REQUIRED_NOT_NULL
);
agrees!(a_unit_is_required, (), REQUIRED_NULL);
agrees!(a_unit_struct_is_required, Unit, REQUIRED_NULL);
agrees!(
    a_deserialize_with_boxed_option_is_required,
    #[serde(deserialize_with = "read_option")]
    Box<Option<u8>>,
    REQUIRED
);
agrees!(
    a_with_boxed_option_is_required,
    #[serde(with = "boxed_option")]
    Box<Option<u8>>,
    REQUIRED
);
agrees!(
    a_deserialize_with_nullable_is_required,
    #[serde(deserialize_with = "read_nullable")]
    Nullable<u8>,
    REQUIRED
);
agrees!(
    a_deserialize_with_option_is_required_and_nullable,
    #[serde(deserialize_with = "read_plain_option")]
    Option<u8>,
    REQUIRED
);
agrees!(
    a_with_option_is_required_and_nullable,
    #[serde(with = "plain_option")]
    Option<u8>,
    REQUIRED
);
agrees!(
    a_deserialize_with_option_skipped_when_none_is_required_and_nullable,
    #[serde(
        deserialize_with = "read_plain_option",
        skip_serializing_if = "Option::is_none"
    )]
    Option<u8>,
    REQUIRED
);
agrees!(
    a_deserialize_with_required_option_is_required_and_nullable,
    #[serde(deserialize_with = "read_plain_option")]
    #[json_schema(required)]
    Option<u8>,
    REQUIRED
);
agrees!(
    a_deserialize_with_default_is_optional,
    #[serde(default, deserialize_with = "read_option")]
    Box<Option<u8>>,
    OPTIONAL
);

// With a schema of its own, a field's type need not implement `ToJsonSchema`.
agrees!(
    a_cell_of_an_option_is_optional,
    #[json_schema(with = "Option<u8>")]
    Cell<Option<u8>>,
    OPTIONAL
);
agrees!(
    a_ref_cell_of_an_option_is_optional,
    #[json_schema(with = "Option<u8>")]
    RefCell<Option<u8>>,
    OPTIONAL
);
agrees!(
    a_mutex_of_an_option_is_optional,
    #[json_schema(with = "Option<u8>")]
    Mutex<Option<u8>>,
    OPTIONAL
);
agrees!(
    a_rw_lock_of_an_option_is_optional,
    #[json_schema(with = "Option<u8>")]
    RwLock<Option<u8>>,
    OPTIONAL
);
agrees!(
    a_cow_of_an_option_is_optional,
    #[json_schema(with = "Option<u8>")]
    Cow<'static, Option<u8>>,
    OPTIONAL
);
agrees!(
    a_cell_of_a_number_is_required,
    #[json_schema(with = "u8")]
    Cell<u8>,
    REQUIRED_NOT_NULL
);
agrees!(
    a_value_with_the_schema_of_an_option_is_required,
    #[json_schema(with = "Option<u8>")]
    Value,
    REQUIRED
);

fn option_schema(generator: &mut SchemaGenerator) -> JsonSchema {
    Option::<u8>::json_schema_with(generator)
}

agrees!(
    a_boxed_option_with_a_schema_function_is_optional,
    #[json_schema(schema_with = "option_schema")]
    Box<Option<u8>>,
    OPTIONAL
);

/// serde reads `Rc` and `Arc` only with its `rc` feature, so these have no agreement test.
#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct Counted {
    #[json_schema(with = "Option<u8>")]
    rc: Rc<Option<u8>>,
    #[json_schema(with = "Option<u8>")]
    arc: Arc<Option<u8>>,
    #[json_schema(required)]
    kept: Box<Option<u8>>,
}

#[test]
fn counted_options_are_optional_and_required_keeps_a_boxed_option_required() {
    let expected: Option<Vec<String>> = Some(vec!["kept".to_string()]);
    let actual: Option<Vec<String>> = Counted::json_schema().expect("schema").required;
    assert_eq!(expected, actual);
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Aliased {
    #[serde(alias = "b")]
    a: Box<Option<u8>>,
}

#[test]
fn an_aliased_boxed_option_takes_at_most_one_name() {
    assert_agrees::<Aliased>(
        &[
            json!({}),
            json!({"a": 1}),
            json!({"b": 1}),
            json!({"a": 1, "b": 1}),
        ],
        &[true, true, true, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum Variants {
    Struct { a: Box<Option<u8>>, b: u8 },
}

#[test]
fn a_boxed_option_in_a_struct_variant_is_optional() {
    assert_agrees::<Variants>(
        &[json!({"Struct": {"b": 1}}), json!({"Struct": {"a": 1}})],
        &[true, false],
    );
}

/// A field that holds its own struct, through `Self`.
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Recursive {
    next: Box<Option<Self>>,
}

#[test]
fn a_boxed_option_of_its_own_struct_is_optional() {
    assert_agrees::<Recursive>(
        &[
            json!({}),
            json!({"next": {}}),
            json!({"next": null}),
            json!({"next": 1}),
        ],
        &[true, true, true, false],
    );
}

#[derive(json_schema_rs_macro::Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OurDeserialize {
    a: Box<Option<u8>>,
    b: TransparentTuple,
    c: Newtype,
}

#[test]
fn our_deserialize_derive_reads_the_same_absent_fields() {
    assert_agrees::<OurDeserialize>(&[json!({"c": 1}), json!({"a": 1, "b": 1})], &[true, false]);
}

#[derive(ToJsonSchema)]
#[expect(dead_code)]
struct BoxedOption {
    a: Box<Option<u8>>,
}

#[test]
fn openapi_30_writes_a_boxed_option_as_an_optional_nullable() {
    let expected: Value = json!({
        "type": "object",
        "properties": {
            "a": { "type": "number", "multipleOf": 1, "nullable": true, "minimum": 0, "maximum": 255 }
        }
    });
    let actual: Value = generated::<BoxedOption>(TargetDialect::OpenApi30).to_value();
    assert_eq!(expected, actual);
}

#[derive(serde::Serialize, Deserialize, ToJsonSchema)]
struct PlainOption {
    a: Option<u8>,
}

#[derive(serde::Serialize, Deserialize, ToJsonSchema)]
struct WrittenWith {
    #[serde(serialize_with = "write_plain_option")]
    a: Option<u8>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct DefaultReadWith {
    #[serde(default, deserialize_with = "read_plain_option")]
    a: Option<u8>,
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct DefaultWith {
    #[serde(default, with = "plain_option")]
    a: Option<u8>,
}

#[derive(Default, Deserialize, ToJsonSchema)]
#[serde(default)]
struct ContainerDefault {
    #[serde(deserialize_with = "read_plain_option")]
    a: Option<u8>,
}

/// Asserts that `T`'s properties and required keys are [`PlainOption`]'s.
fn assert_plain_option<T: ToJsonSchema>() {
    let expected: JsonSchema = PlainOption::json_schema().expect("schema");
    let actual: JsonSchema = T::json_schema().expect("schema");
    assert_eq!(
        (expected.properties, expected.required),
        (actual.properties, actual.required)
    );
}

#[test]
fn serialize_with_leaves_an_option_optional_with_its_inner_schema() {
    assert_plain_option::<WrittenWith>();
}

/// A default makes the field optional, so an absent key stands for `None`, as for a plain
/// `Option` field (`json_schema_rs::integer::deserialize` in generated code reads this way).
#[test]
fn a_defaulted_deserialize_with_option_is_optional_with_its_inner_schema() {
    assert_plain_option::<DefaultReadWith>();
    assert_plain_option::<DefaultWith>();
    assert_plain_option::<ContainerDefault>();
}

#[test]
fn a_defaulted_deserialize_with_option_agrees_with_serde_except_on_null() {
    let instances: [Value; 3] = [json!({}), json!({"a": 1}), json!({"a": "1"})];
    let expected: [bool; 3] = [true, true, false];
    assert_agrees::<DefaultReadWith>(&instances, &expected);
    assert_agrees::<DefaultWith>(&instances, &expected);
    assert_agrees::<ContainerDefault>(&instances, &expected);
}
#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
enum ReadWithVariants {
    Struct {
        #[serde(deserialize_with = "read_plain_option")]
        a: Option<u8>,
        #[serde(with = "plain_option")]
        b: Option<u8>,
    },
}

#[test]
fn a_deserialize_with_option_in_a_struct_variant_is_required_and_nullable() {
    assert_agrees::<ReadWithVariants>(
        &[
            json!({"Struct": {"a": null, "b": null}}),
            json!({"Struct": {"a": 1, "b": 2}}),
            json!({"Struct": {"a": 1}}),
            json!({"Struct": {"b": 1}}),
            json!({"Struct": {}}),
        ],
        &[true, true, false, false, false],
    );
}

#[derive(json_schema_rs_macro::Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct OurReadWith {
    #[serde(deserialize_with = "read_plain_option")]
    a: Option<u8>,
    #[serde(default, deserialize_with = "read_plain_option")]
    b: Option<u8>,
}

#[test]
fn our_deserialize_derive_reads_a_deserialize_with_option_the_same() {
    assert_agrees::<OurReadWith>(
        &[
            json!({"a": null}),
            json!({"a": 1, "b": 2}),
            json!({"a": null, "b": 2}),
            json!({}),
            json!({"b": 1}),
        ],
        &[true, true, true, false, false],
    );
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct Inner {
    x: u8,
}

fn read_inner<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Inner>, D::Error> {
    Option::deserialize(deserializer)
}

#[derive(Deserialize, ToJsonSchema)]
#[expect(dead_code)]
struct FlattenedReadWith {
    p: u8,
    #[serde(flatten, deserialize_with = "read_inner")]
    inner: Option<Inner>,
}

#[test]
fn a_flattened_deserialize_with_option_agrees_with_serde() {
    assert_agrees::<FlattenedReadWith>(
        &[
            json!({"p": 1}),
            json!({"p": 1, "x": 2}),
            json!({"p": 1, "x": null}),
            json!({"p": 1, "x": "2"}),
            json!({"x": 2}),
        ],
        &[true, true, true, true, false],
    );
}
