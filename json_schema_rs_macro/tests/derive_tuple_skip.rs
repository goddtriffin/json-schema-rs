//! Integration test: a tuple struct or tuple variant takes one array element for each field serde
//! reads. A field marked `skip` or `skip_deserializing` takes none (serde fills it in from its
//! default); `skip_serializing` alone keeps its element, since the schema follows what serde
//! reads. A newtype struct keeps its one field whatever its attributes, as serde does, while a
//! newtype variant whose field serde skips reads as a unit variant. The agreement tests run the
//! same instances through serde and through the derived schema, on every target, for the model
//! (`schema()`) and the target document (`to_value()`) alike; the round-trip tests check that
//! what serde writes validates.

use json_schema_rs::{
    GeneratedSchema, ReverseCodeGenSettings, Schema, SchemaGenerator, TargetDialect, ToJsonSchema,
};
use json_schema_rs_macro::ToJsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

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

/// The model and the parsed document of `T`'s schema on `target`, and the document's text.
fn schemas<T: ToJsonSchema>(target: TargetDialect) -> (Schema, Schema, String) {
    let generated: GeneratedSchema = SchemaGenerator::new(ReverseCodeGenSettings {
        dialect: Some(target),
        ..ReverseCodeGenSettings::default()
    })
    .into_root_schema_for::<T>()
    .expect("schema");
    let model: Schema = Schema::from(generated.schema().clone());
    let text: String = generated.to_value().to_string();
    let document: Schema = Schema::try_from(text.as_str()).expect("parse");
    (model, document, text)
}

/// Asserts that serde reads `T` from the text of `instances` as `expected` says, and that, on
/// every target, the model and the document of `T` accept the same ones. serde reads the text,
/// not the `Value`: `serde_json::Value` hands an empty array to a tuple variant as a unit.
fn assert_agrees<T: ToJsonSchema + for<'de> Deserialize<'de>>(
    instances: &[Value],
    expected: &[bool],
) {
    let serde: Vec<bool> = instances
        .iter()
        .map(|instance: &Value| serde_json::from_str::<T>(&instance.to_string()).is_ok())
        .collect();
    assert_eq!(expected, serde.as_slice(), "serde's verdicts");
    for target in EVERY_TARGET {
        let (model, document, text) = schemas::<T>(target);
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

/// Asserts that what serde writes for `value` validates against `T`'s schema on every target.
fn assert_output_validates<T: ToJsonSchema + Serialize>(value: &T) {
    let output: Value = serde_json::to_value(value).expect("serialize");
    for target in EVERY_TARGET {
        let (model, document, text) = schemas::<T>(target);
        let expected: Vec<bool> = vec![true, true];
        let actual: Vec<bool> = vec![
            json_schema_rs::validate(&model, &output).is_ok(),
            json_schema_rs::validate(&document, &output).is_ok(),
        ];
        assert_eq!(expected, actual, "{target:?} {output}: {text}");
    }
}

/// A type with no schema: a skipped field need not have one.
#[derive(Default, Serialize)]
struct NoSchema;

#[derive(Deserialize, Serialize, ToJsonSchema)]
struct SkipFirst(#[serde(skip)] NoSchema, String);

#[derive(Deserialize, Serialize, ToJsonSchema)]
struct SkipDeserializingLast(u8, #[serde(skip_deserializing)] u8);

#[derive(Deserialize, Serialize, ToJsonSchema)]
#[expect(dead_code)]
struct SkipSerializingLast(u8, #[serde(skip_serializing)] u8);

#[derive(Deserialize, Serialize, ToJsonSchema)]
#[expect(dead_code)]
struct EverySkipped(#[serde(skip)] u8, #[serde(skip)] u8);

#[derive(Deserialize, Serialize, ToJsonSchema)]
#[expect(dead_code)]
struct Mixed(
    #[serde(skip)] u8,
    String,
    #[serde(skip_deserializing)] u8,
    bool,
);

#[derive(Deserialize, Serialize, ToJsonSchema)]
struct NewtypeSkip(#[serde(skip)] u8);

#[derive(Deserialize, Serialize, ToJsonSchema)]
enum External {
    Tuple(#[serde(skip)] u8, String),
    TupleSkipDeserializing(u8, #[serde(skip_deserializing)] u8),
    TupleSkipSerializing(u8, #[serde(skip_serializing)] u8),
    TupleEverySkipped(#[serde(skip)] u8, #[serde(skip)] u8),
    Newtype(#[serde(skip)] u8),
    NewtypeSkipDeserializing(#[serde(skip_deserializing)] u8),
    NewtypeSkipSerializing(#[serde(skip_serializing)] u8),
}

#[derive(Deserialize, Serialize, ToJsonSchema)]
#[serde(tag = "t", content = "c")]
enum Adjacent {
    Tuple(#[serde(skip)] u8, String),
    TupleSkipDeserializing(u8, #[serde(skip_deserializing)] u8),
    Newtype(#[serde(skip)] u8),
}

#[derive(Deserialize, Serialize, ToJsonSchema)]
#[serde(untagged)]
enum Untagged {
    Tuple(#[serde(skip)] u8, String),
    Newtype(#[serde(skip)] u8),
}

#[derive(Deserialize, Serialize, ToJsonSchema)]
#[serde(tag = "t")]
enum Internal {
    Unit,
    Newtype(#[serde(skip)] u8),
}

/// Every variant reads as a unit variant, so the enum is a set of names.
#[derive(Deserialize, Serialize, ToJsonSchema)]
enum Names {
    Unit,
    Newtype(#[serde(skip)] u8),
}

#[test]
fn skip_field_takes_no_element() {
    assert_agrees::<SkipFirst>(
        &[json!(["s"]), json!([1, "s"]), json!([]), json!(["s", "s"])],
        &[true, false, false, false],
    );
}

#[test]
fn skip_deserializing_field_takes_no_element() {
    assert_agrees::<SkipDeserializingLast>(
        &[json!([1]), json!([1, 2]), json!([])],
        &[true, false, false],
    );
}

#[test]
fn skip_serializing_field_keeps_its_element() {
    assert_agrees::<SkipSerializingLast>(
        &[json!([1, 2]), json!([1]), json!([1, 2, 3])],
        &[true, false, false],
    );
}

#[test]
fn tuple_struct_with_every_field_skipped_is_an_empty_array() {
    assert_agrees::<EverySkipped>(
        &[json!([]), json!([1]), json!(null), json!({})],
        &[true, false, false, false],
    );
}

#[test]
fn mixed_skips_keep_the_read_fields_in_order() {
    assert_agrees::<Mixed>(
        &[
            json!(["s", true]),
            json!([1, "s", 2, true]),
            json!(["s", 2, true]),
            json!([true, "s"]),
        ],
        &[true, false, false, false],
    );
}

#[test]
fn newtype_struct_reads_its_skipped_field() {
    assert_agrees::<NewtypeSkip>(
        &[json!(1), json!([]), json!(null), json!([1])],
        &[true, false, false, false],
    );
}

#[test]
fn external_tuple_variant_takes_no_element_for_a_skipped_field() {
    assert_agrees::<External>(
        &[
            json!({"Tuple": ["s"]}),
            json!({"Tuple": [1, "s"]}),
            json!({"TupleSkipDeserializing": [1]}),
            json!({"TupleSkipDeserializing": [1, 2]}),
            json!({"TupleSkipSerializing": [1, 2]}),
            json!({"TupleSkipSerializing": [1]}),
            json!({"TupleEverySkipped": []}),
            json!({"TupleEverySkipped": [1]}),
        ],
        &[true, false, true, false, true, false, true, false],
    );
}

#[test]
fn external_newtype_variant_with_a_skipped_field_reads_as_unit() {
    assert_agrees::<External>(
        &[
            json!("Newtype"),
            json!({"Newtype": 1}),
            json!("NewtypeSkipDeserializing"),
            json!({"NewtypeSkipDeserializing": 1}),
            json!("NewtypeSkipSerializing"),
            json!({"NewtypeSkipSerializing": 1}),
        ],
        &[true, false, true, false, false, true],
    );
}

#[test]
fn adjacent_tuple_variant_takes_no_element_for_a_skipped_field() {
    assert_agrees::<Adjacent>(
        &[
            json!({"t": "Tuple", "c": ["s"]}),
            json!({"t": "Tuple", "c": [1, "s"]}),
            json!({"t": "TupleSkipDeserializing", "c": [1]}),
            json!({"t": "TupleSkipDeserializing", "c": [1, 2]}),
        ],
        &[true, false, true, false],
    );
}

#[test]
fn adjacent_newtype_variant_with_a_skipped_field_requires_null_content() {
    assert_agrees::<Adjacent>(
        &[
            json!({"t": "Newtype", "c": null}),
            json!({"t": "Newtype"}),
            json!({"t": "Newtype", "c": 1}),
        ],
        &[true, false, false],
    );
}

#[test]
fn untagged_variants_with_a_skipped_field() {
    assert_agrees::<Untagged>(
        &[json!(["s"]), json!([1, "s"]), json!(null), json!(1)],
        &[true, false, true, false],
    );
}

#[test]
fn internal_newtype_variant_with_a_skipped_field_reads_as_unit() {
    assert_agrees::<Internal>(
        &[
            json!({"t": "Newtype"}),
            json!({"t": "Newtype", "x": 1}),
            json!({"t": "Unit"}),
            json!({"t": "Other"}),
        ],
        &[true, true, true, false],
    );
}

#[test]
fn enum_of_units_and_skipped_newtypes_reads_names() {
    assert_agrees::<Names>(
        &[
            json!("Unit"),
            json!("Newtype"),
            json!({"Newtype": 1}),
            json!("Other"),
        ],
        &[true, true, false, false],
    );
}

#[test]
fn tuple_struct_output_validates() {
    assert_output_validates(&SkipFirst(NoSchema, "s".to_string()));
}

#[test]
fn tuple_struct_with_every_field_skipped_output_validates() {
    assert_output_validates(&EverySkipped(1, 2));
}

#[test]
fn external_tuple_variant_output_validates() {
    assert_output_validates(&External::Tuple(1, "s".to_string()));
}

#[test]
fn external_newtype_variant_with_a_skipped_field_output_validates() {
    assert_output_validates(&External::Newtype(1));
}

#[test]
fn adjacent_tuple_variant_output_validates() {
    assert_output_validates(&Adjacent::Tuple(1, "s".to_string()));
}

#[test]
fn untagged_tuple_variant_output_validates() {
    assert_output_validates(&Untagged::Tuple(1, "s".to_string()));
}

#[test]
fn internal_newtype_variant_with_a_skipped_field_output_validates() {
    assert_output_validates(&Internal::Newtype(1));
}
